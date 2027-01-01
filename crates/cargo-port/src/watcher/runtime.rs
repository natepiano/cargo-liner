use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver as StdReceiver;
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;

use notify::Config;
use notify::Event;
use notify::EventKindMask;
use notify::RecommendedWatcher;
use notify::Watcher;
use tui_pane::PERF_LOG_TARGET;

use super::event_visibility_cache::GitEventVisibilityCache;
use super::events;
use super::events::WatcherBackgroundSinks;
use super::probe;
use super::probe::FolderProbeOutcome;
use super::probe::NewProjectProbeInputs;
use super::refresh;
use super::roots;
use super::roots::CandidateProbeResult;
use super::roots::CargoHome;
use super::roots::RegisteredRoots;
use super::roots::WatchRegistration;
use super::skip::WatchSkipSet;
use crate::channel;
use crate::channel::Receiver;
use crate::channel::Sender;
use crate::channel::TryRecvError;
use crate::config;
use crate::config::NonRustInclusion;
use crate::config::WatcherConfig;
use crate::constants::CARGO_TOML;
use crate::http::HttpClient;
use crate::lint::RuntimeHandle;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::CheckoutGitDirectory;
use crate::project::CommonGitDirectory;
use crate::project::GitRefreshScope;
use crate::project::MetadataTargetDirectory;
#[cfg(test)]
use crate::project::ProjectFields;
use crate::project::WorkspaceMetadataStore;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::ExcludeDirs;
use crate::scan::MetadataDispatchContext;
use crate::scan::MetadataRefreshQueue;
use crate::scan::SourceMeasurements;

#[cfg(test)]
#[path = "discovery_event_tests.rs"]
mod discovery_event_tests;

#[cfg(test)]
#[path = "project_retirement_tests.rs"]
mod project_retirement_tests;

/// Request to register an already-known project with the watcher.
pub(crate) struct WatchRequest {
    /// Display path (e.g. `~/foo/bar`).
    pub project_label: String,
    /// Absolute filesystem path to the project root.
    pub abs_path:      AbsolutePath,
    /// Absolute path of the containing git repo root when known.
    pub repo_root:     Option<AbsolutePath>,
}

pub(crate) enum WatcherMsg {
    Register(WatchRequest),
    InitialRegistrationComplete,
}

/// Spawn a unified background watcher thread. Watches the include
/// directories with filtered folder watches and handles disk-usage updates,
/// new-project detection, and deleted-project detection.
pub(crate) struct WatcherSpawn<'a> {
    pub watch_roots:         &'a [AbsolutePath],
    pub background_tx:       Sender<BackgroundMsg>,
    pub source_measurements: Arc<SourceMeasurements>,
    pub non_rust:            NonRustInclusion,
    pub exclude_dirs:        ExcludeDirs,
    pub client:              HttpClient,
    pub lint_runtime:        Option<RuntimeHandle>,
    pub metadata_store:      Arc<Mutex<WorkspaceMetadataStore>>,
    pub metadata_refreshes:  MetadataRefreshQueue,
}

pub(crate) fn spawn_watcher(spawn: WatcherSpawn<'_>) -> Sender<WatcherMsg> {
    let WatcherSpawn {
        watch_roots,
        background_tx,
        source_measurements,
        non_rust,
        exclude_dirs,
        client,
        lint_runtime,
        metadata_store,
        metadata_refreshes,
    } = spawn;
    let (watch_tx, watch_rx) = channel::unbounded();
    let (notify_tx, notify_rx) = mpsc::channel();
    let handler = move |res| {
        let _ = notify_tx.send(res);
    };
    // `Config::with_event_kinds(EventKindMask::CORE)` excludes access events. Linux inotify reports
    // file opens/reads/closes, so a build or lint reading watched .rs/Cargo.toml files would
    // trigger another lint and perpetually repeat. macOS FSEvents and Windows emit no access
    // events, so this is a no-op there.
    //
    // `Config::with_follow_symlinks(false)` matches discovery and disk-usage walkers, which default
    // to not following links. Symlink-only trees never become displayed projects, so watches add
    // only cost. notify defaults to following links; Linux passes this to its directory walker,
    // so a NixOS /etc/nixos/result closure can expand hundreds of directories into tens of
    // thousands. One Permission denied aborts the whole root after paying the traversal cost,
    // leaving it unwatched. FSEvents and Windows never read this flag.
    let config = Config::default()
        .with_event_kinds(EventKindMask::CORE)
        .with_follow_symlinks(false);
    let Ok(watcher) = RecommendedWatcher::new(handler, config) else {
        return watch_tx;
    };
    let registration = if cfg!(target_os = "macos") {
        WatchRegistration::RecursiveRoot
    } else {
        WatchRegistration::PerFolder
    };
    let metadata_dispatch = MetadataDispatchContext {
        handle: client.handle.clone(),
        sender: background_tx.clone(),
        metadata_store,
        metadata_refreshes,
        metadata_limit: Arc::new(tokio::sync::Semaphore::new(
            config::active_config().scan.metadata_concurrency.get(),
        )),
    };
    let startup = WatcherLoopStartup {
        registration,
        cargo_home: roots::resolve_cargo_home(),
        watch_roots: watch_roots.to_vec(),
        background_tx,
        source_measurements,
        non_rust,
        exclude_dirs,
        client,
        lint_runtime,
        metadata_dispatch,
    };

    spawn_watcher_thread(startup, watch_rx, notify_rx, watcher);

    watch_tx
}

/// The watcher-loop inputs before the roots are registered — the raw
/// `watch_roots` request rather than the [`RegisteredRoots`] witness the loop
/// consumes. [`spawn_watcher_thread`] turns one into a [`WatcherLoopContext`]
/// on the watcher thread, which is what keeps registration off the caller.
struct WatcherLoopStartup {
    registration:        WatchRegistration,
    cargo_home:          CargoHome,
    watch_roots:         Vec<AbsolutePath>,
    background_tx:       Sender<BackgroundMsg>,
    source_measurements: Arc<SourceMeasurements>,
    non_rust:            NonRustInclusion,
    exclude_dirs:        ExcludeDirs,
    client:              HttpClient,
    lint_runtime:        Option<RuntimeHandle>,
    metadata_dispatch:   MetadataDispatchContext,
}

impl WatcherLoopStartup {
    /// Install filtered folder watches on the watcher thread, before draining
    /// project registrations and queued filesystem events.
    fn register(self, watcher: &mut impl Watcher) -> WatcherLoopContext {
        let started = Instant::now();
        let skips = known_target_skips(&self.metadata_dispatch, self.watch_roots.iter());
        let (mut registered_roots, failures) = match self.registration {
            WatchRegistration::RecursiveRoot => roots::register_watch_roots_with_skips(
                watcher,
                &self.watch_roots,
                skips,
                self.registration,
            ),
            WatchRegistration::PerFolder => {
                roots::register_discovery_roots(watcher, &self.watch_roots, skips)
            },
        };
        for failure in &failures {
            tracing::error!(
                dir = %failure.dir.display(),
                reason = %failure.reason,
                "watcher_root_registration_failed"
            );
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            requested = self.watch_roots.len(),
            registered = registered_roots.dirs().len(),
            failed = failures.len(),
            elapsed_ms = tui_pane::perf_log_ms(started.elapsed().as_millis()),
            "watcher_root_registration_complete"
        );
        roots::register_cargo_home_watch(watcher, &mut registered_roots, &self.cargo_home);
        WatcherLoopContext {
            watcher_config:      config::active_config().watcher,
            watch_roots:         registered_roots,
            cargo_home:          self.cargo_home,
            background_tx:       self.background_tx,
            source_measurements: self.source_measurements,
            non_rust:            self.non_rust,
            exclude_dirs:        self.exclude_dirs,
            client:              self.client,
            lint_runtime:        self.lint_runtime,
            metadata_dispatch:   self.metadata_dispatch,
        }
    }
}

struct WatcherLoopContext {
    watcher_config:      WatcherConfig,
    watch_roots:         RegisteredRoots,
    cargo_home:          CargoHome,
    background_tx:       Sender<BackgroundMsg>,
    source_measurements: Arc<SourceMeasurements>,
    non_rust:            NonRustInclusion,
    exclude_dirs:        ExcludeDirs,
    client:              HttpClient,
    lint_runtime:        Option<RuntimeHandle>,
    metadata_dispatch:   MetadataDispatchContext,
}

fn spawn_watcher_thread<W: Watcher + Send + 'static>(
    startup: WatcherLoopStartup,
    watch_rx: Receiver<WatcherMsg>,
    notify_rx: StdReceiver<notify::Result<Event>>,
    mut watcher_guard: W,
) -> JoinHandle<()> {
    scan::spawn_watcher_work(move || {
        let ctx = startup.register(&mut watcher_guard);
        watcher_loop(&ctx, &watch_rx, &notify_rx, watcher_guard);
    })
}

/// `GitRefreshDemand` records the widest requested checkout probe until the watcher launches it.
/// A wider `GitRefreshScope` has a higher stored rank, so `fetch_max` keeps the widest request.
#[derive(Default)]
pub struct GitRefreshDemand(AtomicU8);

impl GitRefreshDemand {
    /// The stored rank with no request.
    const ABSENT: u8 = 0;
    /// The stored rank of a `GitRefreshScope::Full` request.
    const FULL: u8 = 2;
    /// The stored rank of a `GitRefreshScope::RefsOnly` request.
    const REFS_ONLY: u8 = 1;

    pub(super) fn request(&self, scope: GitRefreshScope) {
        let rank = match scope {
            GitRefreshScope::RefsOnly => Self::REFS_ONLY,
            GitRefreshScope::Full => Self::FULL,
        };
        self.0.fetch_max(rank, Ordering::Relaxed);
    }

    pub(super) fn take(&self) -> GitRefreshRequest {
        match self.0.swap(Self::ABSENT, Ordering::Relaxed) {
            Self::FULL => GitRefreshRequest::Pending(GitRefreshScope::Full),
            Self::REFS_ONLY => GitRefreshRequest::Pending(GitRefreshScope::RefsOnly),
            _ => GitRefreshRequest::Absent,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GitRefreshRequest {
    Pending(GitRefreshScope),
    Absent,
}

#[cfg(test)]
thread_local! {
    pub(super) static MANIFEST_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Per-project tracking state.
pub struct ProjectEntry {
    pub(super) git_event_visibility: Mutex<GitEventVisibilityCache>,
    pub git_refresh_demand:          GitRefreshDemand,
    pub label:                       String,
    pub abs_path:                    AbsolutePath,
    pub repo_root:                   Option<AbsolutePath>,
    /// The resolved on-disk git directory. For normal repos this is
    /// `repo_root/.git`; for worktrees it follows the `.git` file to the
    /// real directory (e.g. `<main-repo>/.git/worktrees/<name>`).
    pub git_dir:                     Option<AbsolutePath>,
    /// The shared git directory that holds branch refs. For linked worktrees
    /// this points at the primary repo's `.git` directory.
    pub common_git_dir:              Option<AbsolutePath>,
}

impl ProjectEntry {
    /// Whether the project's manifest still exists on disk. A
    /// `rm -rf` of a worktree removes `Cargo.toml` early in its
    /// traversal, so this is the cheapest watcher-side signal that the
    /// project is being torn down.
    pub fn is_alive(&self) -> bool {
        #[cfg(test)]
        MANIFEST_PROBES.with(|probes| probes.set(probes.get() + 1));
        self.abs_path.join(CARGO_TOML).is_file()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    Idle,
    Pending {
        debounce_deadline: Instant,
        max_deadline:      Instant,
    },
    Running,
    RunningDirty,
}

impl WatchState {
    pub(super) fn pending(now: Instant, immediate: bool, watcher_config: &WatcherConfig) -> Self {
        Self::Pending {
            debounce_deadline: if immediate {
                now
            } else {
                now + watcher_config.debounce()
            },
            max_deadline:      now + watcher_config.max_wait(),
        }
    }
}

pub struct WatcherLoopState {
    pub projects:        HashMap<AbsolutePath, ProjectEntry>,
    pub project_parents: HashSet<AbsolutePath>,
    pub pending_disk:    HashMap<String, WatchState>,
    pub pending_git:     HashMap<AbsolutePath, WatchState>,
    pub pending_new:     HashMap<AbsolutePath, Instant>,
    pub discovered:      HashSet<AbsolutePath>,
    pub registration:    WatcherRegistrationPhase,
    pub buffered_events: Vec<Event>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatcherRegistrationPhase {
    #[default]
    Initializing,
    Reconciling,
    Replaying,
    Ready,
}

impl WatcherRegistrationPhase {
    pub const fn is_initializing(self) -> bool {
        matches!(self, Self::Initializing | Self::Reconciling)
    }
}

impl WatcherLoopState {
    /// Release watcher work for projects below a removed folder.
    pub(super) fn retire_projects_under(&mut self, path: &Path) -> Vec<AbsolutePath> {
        let removed: Vec<_> = self
            .projects
            .keys()
            .filter(|root| root.starts_with(path))
            .cloned()
            .collect();
        for root in &removed {
            if let Some(entry) = self.projects.remove(root) {
                self.pending_disk.remove(&entry.label);
                self.discovered.remove(root);
                if let Some(parent) = root.parent()
                    && !self
                        .projects
                        .keys()
                        .any(|project| project.parent() == Some(parent))
                {
                    self.project_parents.remove(parent);
                }
                if let Some(key) = refresh::git_refresh_key(&entry)
                    && !self
                        .projects
                        .values()
                        .any(|project| refresh::git_refresh_key(project).as_ref() == Some(&key))
                {
                    self.pending_git.remove(&key);
                }
            }
        }
        removed
    }

    fn new() -> Self {
        Self {
            projects:        HashMap::new(),
            project_parents: HashSet::new(),
            pending_disk:    HashMap::new(),
            pending_git:     HashMap::new(),
            pending_new:     HashMap::new(),
            discovered:      HashSet::new(),
            registration:    WatcherRegistrationPhase::Initializing,
            buffered_events: Vec::new(),
        }
    }
}

fn watcher_loop<W: Watcher + Send + 'static>(
    ctx: &WatcherLoopContext,
    watch_rx: &Receiver<WatcherMsg>,
    notify_rx: &StdReceiver<notify::Result<Event>>,
    mut watcher: W,
) {
    let WatcherLoopContext {
        background_tx,
        client,
        lint_runtime: _,
        metadata_dispatch,
        ..
    } = ctx;
    let mut registered_roots = ctx.watch_roots.clone();
    let mut state = WatcherLoopState::new();
    let (disk_done_tx, disk_done_rx) = mpsc::channel::<String>();
    let (git_done_tx, git_done_rx) = mpsc::channel::<AbsolutePath>();
    let watcher_config = &ctx.watcher_config;
    let disk_limit = Arc::new(tokio::sync::Semaphore::new(
        watcher_config.disk_concurrency.get(),
    ));
    let git_limit = Arc::new(tokio::sync::Semaphore::new(
        watcher_config.git_concurrency.get(),
    ));

    let mut last_disk_poll = Instant::now();
    let mut tick: u64 = 0;
    loop {
        tick += 1;
        let watch_drain =
            drain_watch_messages(watch_rx, &mut state, &mut watcher, &mut registered_roots);
        if watch_drain.channel_state.is_disconnected() {
            tracing::info!(tick, "watcher_loop_exit_disconnected");
            return;
        }

        roots::replace_skip_set(
            &mut watcher,
            &mut registered_roots,
            known_target_skips(metadata_dispatch, state.projects.keys()),
            &ctx.cargo_home,
        );
        let notify_events = events::drain_notify_events(notify_rx);
        if state.registration.is_initializing() {
            state.buffered_events.extend(notify_events);
            if watch_drain.registration_progress.is_completed() {
                complete_startup_registration(ctx, &mut state, &mut watcher, &mut registered_roots);
            }
        } else {
            dispatch_registered_events(
                ctx,
                &mut state,
                &mut watcher,
                &mut registered_roots,
                notify_events,
            );
        }
        events::drain_completed_refreshes(
            &disk_done_rx,
            &git_done_rx,
            &mut state.pending_disk,
            &mut state.pending_git,
            watcher_config,
        );

        // `refresh::fire_git_updates` launches `state.pending_git` entries whose debounce has
        // expired.
        refresh::fire_git_updates(
            &client.handle,
            &git_limit,
            &git_done_tx,
            background_tx,
            &state.projects,
            &mut state.pending_git,
        );

        refresh::schedule_disk_poll_with_config(
            Instant::now(),
            &mut last_disk_poll,
            &state.projects,
            &mut state.pending_disk,
            watcher_config,
        );

        // `refresh::fire_disk_updates` recalculates `state.pending_disk` entries whose debounce has
        // expired.
        refresh::fire_disk_updates(
            &client.handle,
            &disk_limit,
            &disk_done_tx,
            background_tx,
            &state.projects,
            &mut state.pending_disk,
            metadata_dispatch,
        );

        apply_probe_outcomes(ctx, &mut state, &mut watcher, &mut registered_roots);

        thread::sleep(watcher_config.poll_interval());
    }
}

fn complete_startup_registration(
    ctx: &WatcherLoopContext,
    state: &mut WatcherLoopState,
    watcher: &mut impl Watcher,
    registered_roots: &mut RegisteredRoots,
) {
    let scan_projects: Vec<_> = state.projects.keys().cloned().collect();
    for path in roots::startup_reconciliation(registered_roots, &scan_projects) {
        if !state.discovered.contains(&path) || !path.is_dir() {
            state.pending_new.insert(path, Instant::now());
        }
    }
    apply_probe_outcomes(ctx, state, watcher, registered_roots);
    let buffered = std::mem::take(&mut state.buffered_events);
    state.registration = WatcherRegistrationPhase::Replaying;
    dispatch_registered_events(ctx, state, watcher, registered_roots, buffered);
    state.registration = WatcherRegistrationPhase::Ready;
}

fn dispatch_registered_events(
    ctx: &WatcherLoopContext,
    state: &mut WatcherLoopState,
    watcher: &mut impl Watcher,
    registered: &mut RegisteredRoots,
    events: Vec<Event>,
) {
    let sinks = WatcherBackgroundSinks {
        background_tx:     &ctx.background_tx,
        lint_runtime:      ctx.lint_runtime.as_ref(),
        metadata_dispatch: Some(&ctx.metadata_dispatch),
    };
    for mut event in events {
        roots::filter_event_paths(registered, &mut event);
        let project_events = match registered.registration() {
            WatchRegistration::RecursiveRoot => vec![event],
            WatchRegistration::PerFolder => events::route_folder_event_with_config(
                watcher,
                registered,
                &event,
                state,
                &ctx.background_tx,
                &ctx.watcher_config,
            ),
        };
        events::process_notify_events(
            0,
            &WatchDrainResult {
                channel_state:         WatchChannelState::Connected,
                registration_progress: WatchRegistrationProgress::Pending,
            },
            project_events,
            registered.dirs(),
            &sinks,
            state,
            &ctx.watcher_config,
        );
    }
}

fn apply_probe_outcomes(
    ctx: &WatcherLoopContext,
    state: &mut WatcherLoopState,
    watcher: &mut impl Watcher,
    registered: &mut RegisteredRoots,
) {
    let outcomes = probe::probe_new_projects(
        &ctx.background_tx,
        &mut state.pending_new,
        &mut state.discovered,
        NewProjectProbeInputs {
            watcher_config:      &ctx.watcher_config,
            source_measurements: &ctx.source_measurements,
            non_rust:            ctx.non_rust,
            exclude_dirs:        &ctx.exclude_dirs,
            client:              &ctx.client,
        },
    );
    for outcome in outcomes {
        apply_folder_probe(watcher, registered, state, &ctx.background_tx, outcome);
    }
}

/// Apply the same probe decision in startup, discovery, and synchronous tests.
pub(super) fn apply_folder_probe(
    watcher: &mut impl Watcher,
    registered: &mut RegisteredRoots,
    state: &mut WatcherLoopState,
    background_tx: &Sender<BackgroundMsg>,
    outcome: FolderProbeOutcome,
) {
    match outcome {
        FolderProbeOutcome::Project(req) => {
            roots::finish_candidate_probe(
                watcher,
                registered,
                &req.abs_path,
                CandidateProbeResult::Project,
            );
            apply_watch_request(req, state, watcher, registered);
        },
        FolderProbeOutcome::NotProject(path) => {
            if !path.is_dir() {
                for root in state.retire_projects_under(&path) {
                    if root != path {
                        let _ = background_tx.send(BackgroundMsg::DiskUsage {
                            path:  root,
                            bytes: 0,
                        });
                    }
                }
                state.discovered.remove(&path);
                let _ = background_tx.send(BackgroundMsg::DiskUsage {
                    path:  path.clone(),
                    bytes: 0,
                });
            }
            roots::finish_candidate_probe(
                watcher,
                registered,
                &path,
                CandidateProbeResult::NotProject,
            );
        },
    }
}

pub struct WatchDrainResult {
    pub channel_state:         WatchChannelState,
    pub registration_progress: WatchRegistrationProgress,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatchChannelState {
    #[default]
    Connected,
    Disconnected,
}

impl WatchChannelState {
    pub const fn is_disconnected(self) -> bool { matches!(self, Self::Disconnected) }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatchRegistrationProgress {
    Completed,
    #[default]
    Pending,
}

impl WatchRegistrationProgress {
    pub const fn is_completed(self) -> bool { matches!(self, Self::Completed) }
}

fn drain_watch_messages(
    watch_rx: &Receiver<WatcherMsg>,
    state: &mut WatcherLoopState,
    watcher: &mut impl Watcher,
    registered_roots: &mut RegisteredRoots,
) -> WatchDrainResult {
    let mut result = WatchDrainResult {
        channel_state:         WatchChannelState::Connected,
        registration_progress: WatchRegistrationProgress::Pending,
    };
    loop {
        match watch_rx.try_recv() {
            Ok(WatcherMsg::Register(req)) => {
                apply_watch_request(req, state, watcher, registered_roots);
            },
            Ok(WatcherMsg::InitialRegistrationComplete) => {
                state.registration = WatcherRegistrationPhase::Reconciling;
                result.registration_progress = WatchRegistrationProgress::Completed;
            },
            Err(TryRecvError::Empty) => return result,
            Err(TryRecvError::Disconnected) => {
                result.channel_state = WatchChannelState::Disconnected;
                return result;
            },
        }
    }
}

fn apply_watch_request(
    req: WatchRequest,
    state: &mut WatcherLoopState,
    watcher: &mut impl Watcher,
    registered_roots: &mut RegisteredRoots,
) {
    register_project_watch_if_needed(&req, watcher, registered_roots);
    if let Some(parent) = req.abs_path.parent() {
        state.project_parents.insert(AbsolutePath::from(parent));
    }
    let git_dir =
        req.repo_root
            .as_deref()
            .and_then(|repo_root| match project::resolve_git_dir(repo_root) {
                CheckoutGitDirectory::Resolved(path) => Some(path),
                CheckoutGitDirectory::MissingEntry
                | CheckoutGitDirectory::UnreadablePointer
                | CheckoutGitDirectory::InvalidPointer => None,
            });
    let common_git_dir = req.repo_root.as_deref().and_then(|repo_root| {
        match project::resolve_common_git_dir(repo_root) {
            CommonGitDirectory::Resolved(path) => Some(path),
            CommonGitDirectory::CheckoutDirectoryUnavailable
            | CommonGitDirectory::UnreadableCommonPointer => None,
        }
    });
    state.discovered.insert(req.abs_path.clone());
    let entry = ProjectEntry {
        git_event_visibility: std::sync::Mutex::new(
            crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
        ),
        git_refresh_demand: GitRefreshDemand::default(),
        label: req.project_label,
        abs_path: req.abs_path.clone(),
        repo_root: req.repo_root,
        git_dir,
        common_git_dir,
    };
    roots::register_project_sources(watcher, registered_roots, &entry);
    state.projects.insert(req.abs_path, entry);
}

fn register_project_watch_if_needed(
    req: &WatchRequest,
    watcher: &mut impl Watcher,
    registered_roots: &mut RegisteredRoots,
) {
    if registered_roots.covers(&req.abs_path) {
        return;
    }
    for failure in roots::register_project_root(watcher, registered_roots, &req.abs_path) {
        tracing::error!(path = %failure.dir.display(), reason = %failure.reason, "watcher_dynamic_root_registration_failed");
    }
}

pub(super) fn known_target_skips<'a>(
    dispatch: &MetadataDispatchContext,
    paths: impl Iterator<Item = &'a AbsolutePath>,
) -> WatchSkipSet {
    let mut skips = WatchSkipSet::default();
    if let Ok(store) = dispatch.metadata_store.lock() {
        for path in store.dispatch_generations.keys() {
            if let MetadataTargetDirectory::Resolved(target) = store.resolved_target_dir(path) {
                skips.add_target_directory(target.clone());
            }
        }
        for path in paths {
            if let MetadataTargetDirectory::Resolved(target) = store.resolved_target_dir(path) {
                skips.add_target_directory(target.clone());
            }
        }
    }
    skips
}

/// Background sinks the watcher fans events out to. Bundled so
/// `process_notify_events` stays under the clippy `too_many_arguments`
/// threshold as more dispatch targets get added.
#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
#[allow(clippy::panic, reason = "tests should panic on unexpected values")]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use crossbeam_channel::RecvTimeoutError;
    use lint::RegisterProjectRequest;
    use mpsc::Receiver as StdReceiver;
    use notify::Config;
    use notify::Event;
    use notify::RecursiveMode;
    use notify::Watcher;
    use notify::WatcherKind;
    use notify::event::DataChange;
    use notify::event::EventKind;
    use notify::event::ModifyKind;
    use tempfile::TempDir;

    use super::roots::WatchRegistration;
    use super::*;
    use crate::channel;
    use crate::channel::Receiver;
    use crate::config::LintIndicator;
    use crate::constants::CARGO_CONFIG_TOML;
    use crate::constants::DOT_CARGO_DIR;
    use crate::lint;
    use crate::project;
    use crate::project::GitStatus;
    use crate::project::GitStatus::Clean;
    use crate::project::GitStatus::Modified;
    use crate::project::RootItem;
    use crate::project::RustProject;
    use crate::scan;
    use crate::test_support;
    use crate::watcher::events;
    use crate::watcher::events::EventContext;
    use crate::watcher::events::WatcherDispatchContext;
    use crate::watcher::probe;
    use crate::watcher::probe::ProjectDirectorySearch;
    use crate::watcher::refresh;
    use crate::watcher::roots::WatchRootRegistrationFailureReason;
    use crate::watcher::watch_test_support;

    const SOURCE_EVENT_LINT_TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn watcher_refresh_deadlines_use_startup_config() {
        let defaults = WatcherConfig::default();
        let debounce_ms = defaults.debounce_ms.get() + 1;
        let max_wait_ms = defaults.max_wait_ms.get() + 1;
        let table = toml::from_str(&format!(
            "[watcher]\ndebounce_ms = {debounce_ms}\nmax_wait_ms = {max_wait_ms}"
        ))
        .expect("watcher timing fixture");
        let config = crate::config::CargoPortConfig::from_table(&table).expect("watcher timings");
        let now = Instant::now();
        let mut pending = HashMap::new();
        refresh::schedule_disk_refresh(&mut pending, "project", now, &config.watcher);
        assert_eq!(
            pending["project"],
            WatchState::Pending {
                debounce_deadline: now + Duration::from_millis(debounce_ms),
                max_deadline:      now + Duration::from_millis(max_wait_ms),
            }
        );
        let next_event = now + Duration::from_millis(1);
        refresh::schedule_disk_refresh(&mut pending, "project", next_event, &config.watcher);
        assert_eq!(
            pending["project"],
            WatchState::Pending {
                debounce_deadline: next_event + Duration::from_millis(debounce_ms),
                max_deadline:      now + Duration::from_millis(max_wait_ms),
            }
        );
    }

    fn test_metadata_dispatch(client: &HttpClient) -> MetadataDispatchContext {
        let (sender, _receiver) = channel::unbounded();
        MetadataDispatchContext {
            handle: client.handle.clone(),
            sender,
            metadata_store: Arc::new(std::sync::Mutex::new(WorkspaceMetadataStore::new())),
            metadata_refreshes: MetadataRefreshQueue::default(),
            metadata_limit: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    /// No-op `notify::Watcher` for unit tests that don't actually
    /// care about filesystem subscriptions. `drain_watch_messages`
    /// and `apply_watch_request` need *something* that implements
    /// Watcher so the ancestor `.cargo/` registry can call
    /// `watch(dir, …)`; this satisfies the trait without touching
    /// the real FS layer. `unwatch` and the configuration knobs
    /// return `Ok(())` / `()` since they're never actually exercised
    /// by the tests.
    struct NoopWatcher;

    impl Watcher for NoopWatcher {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self>
        where
            Self: Sized,
        {
            Ok(Self)
        }

        fn watch(&mut self, _: &Path, _: RecursiveMode) -> notify::Result<()> { Ok(()) }

        fn unwatch(&mut self, _: &Path) -> notify::Result<()> { Ok(()) }

        fn configure(&mut self, _: Config) -> notify::Result<bool> { Ok(true) }

        fn kind() -> WatcherKind
        where
            Self: Sized,
        {
            WatcherKind::NullWatcher
        }
    }

    /// Test double whose `watch()` returns `Err` for any path matching
    /// `fail_on`. Lets the registration test simulate the real-world
    /// case where notify accepts some watch roots and rejects others.
    struct SelectiveFailWatcher {
        fail_on: PathBuf,
    }

    impl Watcher for SelectiveFailWatcher {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self>
        where
            Self: Sized,
        {
            Ok(Self {
                fail_on: PathBuf::new(),
            })
        }

        fn watch(&mut self, path: &Path, _: RecursiveMode) -> notify::Result<()> {
            if path == self.fail_on {
                Err(notify::Error::generic("simulated watch failure"))
            } else {
                Ok(())
            }
        }

        fn unwatch(&mut self, _: &Path) -> notify::Result<()> { Ok(()) }

        fn configure(&mut self, _: Config) -> notify::Result<bool> { Ok(true) }

        fn kind() -> WatcherKind
        where
            Self: Sized,
        {
            WatcherKind::NullWatcher
        }
    }

    /// Regression: `register_watch_roots` is the only constructor of
    /// `RegisteredRoots`, and it must record (not silently drop) every
    /// per-root failure — both `notify::Watcher::watch` errors and
    /// non-directory inputs. The previous `let _ = watcher.watch(...)`
    /// implementation made it impossible to detect that one of several
    /// configured roots had failed to register, so the watcher loop
    /// would run claiming to watch every advertised root while in fact
    /// silently dropping events for one.
    #[test]
    fn register_watch_roots_reports_per_root_failures() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ok_a = tmp.path().join("ok_a");
        let fails = tmp.path().join("fails");
        let ok_b = tmp.path().join("ok_b");
        let missing = tmp.path().join("does_not_exist");
        for dir in [&ok_a, &fails, &ok_b] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let mut watcher = SelectiveFailWatcher {
            fail_on: fails.clone(),
        };
        let dirs = [
            AbsolutePath::from(ok_a.clone()),
            AbsolutePath::from(fails.clone()),
            AbsolutePath::from(ok_b.clone()),
            AbsolutePath::from(missing.clone()),
        ];

        let (registered, failures) = roots::register_watch_roots(&mut watcher, &dirs);

        assert_eq!(
            registered.dirs(),
            &[AbsolutePath::from(ok_a), AbsolutePath::from(ok_b)],
            "only the dirs whose `watch()` succeeded should be in `RegisteredRoots`"
        );
        assert_eq!(failures.len(), 2, "two roots should fail");
        assert_eq!(failures[0].dir.as_path(), fails.as_path());
        assert!(matches!(
            failures[0].reason,
            WatchRootRegistrationFailureReason::Notify(_)
        ));
        assert_eq!(failures[1].dir.as_path(), missing.as_path());
        assert!(matches!(
            failures[1].reason,
            WatchRootRegistrationFailureReason::NotADirectory
        ));
    }

    /// Records every `watch()` and `unwatch()` call so a test can
    /// assert that the watcher API was (or was not) touched for a
    /// given path. Every call returns `Ok` regardless of mode.
    struct RecordingWatcher {
        watched:   Arc<Mutex<Vec<(PathBuf, RecursiveMode)>>>,
        unwatched: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl Watcher for RecordingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self>
        where
            Self: Sized,
        {
            Ok(Self {
                watched:   Arc::new(std::sync::Mutex::new(Vec::new())),
                unwatched: Arc::new(std::sync::Mutex::new(Vec::new())),
            })
        }

        fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            self.watched
                .lock()
                .expect("recording watcher lock")
                .push((path.to_path_buf(), mode));
            Ok(())
        }

        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            self.unwatched
                .lock()
                .expect("recording watcher lock")
                .push(path.to_path_buf());
            Ok(())
        }

        fn configure(&mut self, _: Config) -> notify::Result<bool> { Ok(true) }

        fn kind() -> WatcherKind
        where
            Self: Sized,
        {
            WatcherKind::NullWatcher
        }
    }

    /// Regression: `register_cargo_home_watch` must not register
    /// `~/.cargo` (or `$CARGO_HOME`) when the cargo home is already
    /// inside one of the recursive watch roots. macOS `FSEvents`
    /// tracks one mode per path, so a redundant `NonRecursive` call
    /// would overwrite the recursive subscription — the failure mode
    /// that originally killed event delivery for everything under
    /// `~/rust`.
    #[test]
    fn cargo_home_watch_skipped_when_covered_by_recursive_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cargo_home = tmp.path().join(".cargo");
        std::fs::create_dir_all(&cargo_home).expect("mkdir cargo_home");
        // `registered_roots` contains `cargo_home`'s parent as a recursive root, covering Cargo
        // home.
        let mut registered_roots = RegisteredRoots::from_dirs(vec![AbsolutePath::from(tmp.path())]);

        let mut watcher = RecordingWatcher::new_for_test();
        let watched_handle = Arc::clone(&watcher.watched);

        roots::register_cargo_home_watch(
            &mut watcher,
            &mut registered_roots,
            &CargoHome::Directory(cargo_home),
        );

        let recorded: Vec<(PathBuf, RecursiveMode)> = watched_handle
            .lock()
            .expect("recording watcher lock")
            .clone();
        assert!(
            recorded.is_empty(),
            "cargo home is covered by a recursive root — no extra watch should be registered, \
                 recorded calls: {recorded:?}"
        );
    }

    impl RecordingWatcher {
        fn new_for_test() -> Self {
            Self {
                watched:   Arc::new(std::sync::Mutex::new(Vec::new())),
                unwatched: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    /// **TEST-ONLY** wrapper around any [`notify::Watcher`] that
    /// records every `watch()` call and refuses any subsequent call
    /// that would re-register the same path or land on a path covered
    /// by an existing recursive watch. Used to assert the
    /// architectural invariant below — **not** a production type.
    struct GuardedWatcher<W: notify::Watcher> {
        inner:      W,
        registered: HashMap<PathBuf, RecursiveMode>,
    }

    impl<W: notify::Watcher> GuardedWatcher<W> {
        fn wrap(inner: W) -> Self {
            Self {
                inner,
                registered: HashMap::new(),
            }
        }
    }

    impl<W: notify::Watcher> Watcher for GuardedWatcher<W> {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self>
        where
            Self: Sized,
        {
            Err(notify::Error::generic(
                "GuardedWatcher is test infrastructure; construct via `GuardedWatcher::wrap`",
            ))
        }

        fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            if self.registered.contains_key(path) {
                return Err(notify::Error::generic(&format!(
                    "guarded watcher refused: `{}` already registered",
                    path.display()
                )));
            }
            for (existing, existing_mode) in &self.registered {
                if *existing_mode == RecursiveMode::Recursive
                    && path.starts_with(existing)
                    && existing.as_path() != path
                {
                    return Err(notify::Error::generic(&format!(
                        "guarded watcher refused: `{}` would be shadowed by recursive watch on \
                             `{}` (registering it would silently change the mode of the recursive \
                             watch on macOS FSEvents)",
                        path.display(),
                        existing.display()
                    )));
                }
            }
            self.inner.watch(path, mode)?;
            self.registered.insert(path.to_path_buf(), mode);
            Ok(())
        }

        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            let result = self.inner.unwatch(path);
            self.registered.remove(path);
            result
        }

        fn configure(&mut self, config: Config) -> notify::Result<bool> {
            self.inner.configure(config)
        }

        fn kind() -> WatcherKind
        where
            Self: Sized,
        {
            W::kind()
        }
    }

    /// **ARCHITECTURAL INVARIANT — DO NOT WEAKEN WITHOUT A DESIGN
    /// DISCUSSION WITH THE USER.**
    ///
    /// Decision (2026-04-24): the watcher subsystem registers exactly
    /// one notify watch per path. Recursive watch roots cover
    /// everything inside them; no second `watch()` call may land on a
    /// path already covered by a recursive root. The full per-project
    /// ancestor-watch subsystem was removed for this reason — the
    /// invariant must hold by construction in production code, not by
    /// a runtime guard.
    ///
    /// This invariant exists because macOS `FSEvents` tracks one mode
    /// per path — the original "git status never refreshes for
    /// projects under `~/rust`" bug was caused by a `NonRecursive`
    /// call silently overwriting a `Recursive` watch on the same path.
    ///
    /// The two tests below enforce the invariant from two angles:
    ///   1. `guarded_watcher_rejects_overlap_with_recursive_root` — proves the test-only
    ///      `GuardedWatcher` correctly detects both classes of redundant call (duplicate,
    ///      shadowed).
    ///   2. `startup_registration_introduces_no_overlapping_watches` — runs the production startup
    ///      registration sequence (`register_watch_roots` + `register_cargo_home_watch`) through
    ///      `GuardedWatcher` and asserts no rejection occurs. If anyone adds a redundant
    ///      `watcher.watch()` call anywhere in that sequence, the guard rejects it and the test
    ///      fails.
    ///
    /// **If either test fails, the right response is not to relax the
    /// guard — it is to bring the design conflict back to the user
    /// before changing the behavior.**
    #[test]
    fn guarded_watcher_rejects_overlap_with_recursive_root() {
        let mut guard = GuardedWatcher::wrap(RecordingWatcher::new_for_test());

        // `guard.watch(&root, RecursiveMode::Recursive)` accepts the first recursive root.
        let root = PathBuf::from("/tmp/cargo_port_test_root");
        guard
            .watch(&root, RecursiveMode::Recursive)
            .expect("recursive root accepted");

        // `guard.watch(&root, …)` refuses the same path again because registration would duplicate
        // it.
        let dup_err = guard
            .watch(&root, RecursiveMode::Recursive)
            .expect_err("duplicate watch must be rejected");
        assert!(
            dup_err.to_string().contains("already registered"),
            "duplicate-watch error should be self-explanatory, got: {dup_err}"
        );

        // `guard.watch` refuses `nested` beneath recursive `root`, regardless of `RecursiveMode`.
        let nested = root.join("project");
        let nested_err = guard
            .watch(&nested, RecursiveMode::NonRecursive)
            .expect_err("nested NonRecursive watch must be rejected");
        assert!(
            nested_err
                .to_string()
                .contains("shadowed by recursive watch"),
            "shadowed-watch error should call out the recursive root, got: {nested_err}"
        );

        // `guard.unwatch(&root)` allows `nested` to be registered afterward.
        guard.unwatch(&root).expect("unwatch root");
        guard
            .watch(&nested, RecursiveMode::NonRecursive)
            .expect("after unwatch, nested watch is permitted again");
    }

    /// **ARCHITECTURAL INVARIANT — see preceding test for the design
    /// rationale and the standing decision with the user.**
    ///
    /// Drives the production startup registration sequence
    /// (`register_watch_roots` followed by `register_cargo_home_watch`)
    /// through a `GuardedWatcher`. If any code path inside those
    /// functions issues a redundant `watcher.watch()` call — a
    /// duplicate path, or a path shadowed by an already-registered
    /// recursive root — the guard returns `Err`, the failure is
    /// observable here, and the test fails.
    ///
    /// Inputs are picked to exercise the realistic case: two
    /// recursive roots, a cargo home that lives outside both — exactly
    /// the configuration that uncovered the original bug. Adding a
    /// new `watcher.watch()` call to any helper invoked here will fail
    /// this test if it overlaps an existing registration.
    #[test]
    fn startup_registration_introduces_no_overlapping_watches() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root_a = tmp.path().join("rust");
        let root_b = tmp.path().join("claude");
        let cargo_home = tmp.path().join("cargo_home");
        for dir in [&root_a, &root_b, &cargo_home] {
            std::fs::create_dir_all(dir).expect("mkdir root");
        }
        let watch_roots = [AbsolutePath::from(root_a), AbsolutePath::from(root_b)];
        let cargo_home = CargoHome::Directory(cargo_home);

        for registration in [
            WatchRegistration::PerFolder,
            WatchRegistration::RecursiveRoot,
        ] {
            let mut guard = GuardedWatcher::wrap(RecordingWatcher::new_for_test());

            let (mut registered_roots, failures) = roots::register_watch_roots_with_skips(
                &mut guard,
                &watch_roots,
                WatchSkipSet::default(),
                registration,
            );
            assert!(
                failures.is_empty(),
                "register_watch_roots must not produce per-root failures for non-overlapping inputs; \
                     got: {:?}",
                failures
                    .iter()
                    .map(|f| (f.dir.display().to_string(), f.reason.to_string()))
                    .collect::<Vec<_>>()
            );
            assert_eq!(registered_roots.dirs().len(), watch_roots.len());

            roots::register_cargo_home_watch(&mut guard, &mut registered_roots, &cargo_home);

            // `guard.registered` must contain both `watch_roots` plus external `cargo_home`.
            // Any other count means startup registration dropped a watch or added an overlapping
            // one.
            let expected_count = watch_roots.len() + 1;
            assert_eq!(
                guard.registered.len(),
                expected_count,
                "guard's registered set should contain exactly the recursive roots plus cargo_home; \
                     got: {:?}",
                guard.registered
            );
        }
    }

    /// `try_dispatch_out_of_tree_cargo_config_refresh` must spawn a
    /// metadata refresh for every project nested under the dir that
    /// contains the changed `.cargo/config.toml`. This stands in for
    /// the deleted ancestor-registry dispatch path: when a
    /// `.cargo/config.toml` event arrives via the recursive watch
    /// (e.g. on `<root>/.cargo/config.toml`), every workspace under
    /// `<root>` whose `target-directory` could be redirected by that
    /// config gets re-read.
    #[test]
    fn out_of_tree_cargo_config_refresh_fans_out_to_descendant_projects() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let host = tmp.path().to_path_buf();
        let cargo_dir = host.join(".cargo");
        let event_path = cargo_dir.join("config.toml");
        let project_under = host.join("nested").join("project");
        let project_outside = tmp
            .path()
            .parent()
            .unwrap_or_else(|| tmp.path())
            .join("elsewhere");

        let mut projects = HashMap::new();
        for path in [&project_under, &project_outside] {
            projects.insert(
                AbsolutePath::from(path.clone()),
                ProjectEntry {
                    git_event_visibility: std::sync::Mutex::new(
                        crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                    ),
                    git_refresh_demand:   GitRefreshDemand::default(),
                    label:                path.display().to_string(),
                    abs_path:             AbsolutePath::from(path.clone()),
                    repo_root:            None,
                    git_dir:              None,
                    common_git_dir:       None,
                },
            );
        }
        let watch_roots = vec![AbsolutePath::from(host.clone())];
        let project_parents = HashSet::from([AbsolutePath::from(host.clone())]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };

        let (sender, receiver) = channel::unbounded();
        let dispatch = MetadataDispatchContext {
            handle: test_support::test_runtime().handle().clone(),
            sender,
            metadata_store: Arc::new(std::sync::Mutex::new(WorkspaceMetadataStore::new())),
            metadata_refreshes: MetadataRefreshQueue::default(),
            metadata_limit: Arc::new(tokio::sync::Semaphore::new(1)),
        };

        refresh::try_dispatch_out_of_tree_cargo_config_refresh(
            &event_path,
            &event_context,
            Some(&dispatch),
        );

        let mut refreshed: Vec<AbsolutePath> = Vec::new();
        while let Ok(msg) = receiver.recv_timeout(Duration::from_millis(200)) {
            if let BackgroundMsg::CargoMetadata { workspace_root, .. } = msg {
                refreshed.push(workspace_root);
            }
        }
        assert_eq!(
            refreshed,
            vec![AbsolutePath::from(project_under)],
            "only the project nested under `{}` should be refreshed; outside project must not be",
            host.display()
        );
    }

    // ── is_target_event_for ──────────────────────────────────────────

    #[test]
    fn is_target_event_for_uses_in_tree_default_without_metadata() {
        let root = Path::new("/home/u/proj");
        let in_tree = root.join("target/debug/foo");
        assert!(
            refresh::is_target_event_for(&in_tree, root, None),
            "default: events under <project>/target/ classify as target events"
        );
        let src = root.join("src/main.rs");
        assert!(
            !refresh::is_target_event_for(&src, root, None),
            "events outside target/ are not target events"
        );
    }

    #[test]
    fn is_target_event_for_honors_resolved_out_of_tree_target() {
        let root = Path::new("/home/u/proj");
        let resolved = PathBuf::from("/tmp/custom-target");
        let in_resolved = resolved.join("debug/foo");
        let in_tree_decoy = root.join("target/debug/foo");

        assert!(
            refresh::is_target_event_for(&in_resolved, root, Some(&resolved)),
            "with a resolved out-of-tree target, events there are target events"
        );
        assert!(
            !refresh::is_target_event_for(&in_tree_decoy, root, Some(&resolved)),
            "once the target is redirected, the in-tree <project>/target/ decoy \
                 is no longer treated as a target event"
        );
    }

    #[test]
    fn initial_registration_complete_transitions_watcher_out_of_initializing() {
        let (watch_tx, watch_rx) = channel::unbounded();
        let mut state = WatcherLoopState::new();
        let mut watcher = NoopWatcher;
        let mut registered_roots = RegisteredRoots::default();

        watch_tx
            .send(WatcherMsg::InitialRegistrationComplete)
            .expect("send registration complete");

        let drained =
            drain_watch_messages(&watch_rx, &mut state, &mut watcher, &mut registered_roots);

        assert!(drained.registration_progress.is_completed());
        assert_eq!(state.registration, WatcherRegistrationPhase::Reconciling);
    }

    #[test]
    fn registration_batch_completes_without_metadata_watch_calls() {
        let (watch_tx, watch_rx) = channel::unbounded();
        let project_dir = tempfile::tempdir().expect("tempdir");
        test_support::init_git_repo(project_dir.path());

        watch_tx
            .send(WatcherMsg::Register(WatchRequest {
                project_label: project_dir.path().display().to_string(),
                abs_path:      AbsolutePath::from(project_dir.path()),
                repo_root:     Some(AbsolutePath::from(project_dir.path())),
            }))
            .expect("send register");
        watch_tx
            .send(WatcherMsg::InitialRegistrationComplete)
            .expect("send registration complete");

        let (result_tx, result_rx) = channel::unbounded();
        let watch_thread = std::thread::spawn(move || {
            let mut state = WatcherLoopState::new();
            let mut watcher = NoopWatcher;
            let mut registered_roots = RegisteredRoots::default();
            let drained =
                drain_watch_messages(&watch_rx, &mut state, &mut watcher, &mut registered_roots);
            assert_eq!(state.registration, WatcherRegistrationPhase::Reconciling);
            let client = HttpClient::new_without_github_auth_for_test(
                test_support::test_runtime().handle().clone(),
            )
            .expect("http client");
            let (background_tx, _) = channel::unbounded();
            let ctx = WatcherLoopContext {
                watcher_config: WatcherConfig::default(),
                watch_roots: registered_roots.clone(),
                cargo_home: CargoHome::Unavailable,
                background_tx,
                source_measurements: Arc::default(),
                non_rust: NonRustInclusion::Exclude,
                exclude_dirs: ExcludeDirs::default(),
                metadata_dispatch: test_metadata_dispatch(&client),
                client,
                lint_runtime: None,
            };
            complete_startup_registration(&ctx, &mut state, &mut watcher, &mut registered_roots);
            assert_eq!(state.registration, WatcherRegistrationPhase::Ready);
            let _ = result_tx.send((drained, state.registration.is_initializing()));
        });

        let (drained, initializing) = result_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("drain result without blocking");
        watch_thread.join().expect("watch thread join");

        assert!(drained.registration_progress.is_completed());
        assert!(!initializing);
    }

    fn parent_with_cargo_config(temp: &TempDir) -> PathBuf {
        let parent = temp.path().join("parent");
        let cargo_dir = parent.join(DOT_CARGO_DIR);
        std::fs::create_dir_all(&cargo_dir).expect("mkdir .cargo");
        std::fs::write(cargo_dir.join(CARGO_CONFIG_TOML), "[build]\n").expect("write Cargo config");
        parent
    }

    fn parent_cargo_watches(project: &AbsolutePath) -> Vec<(PathBuf, RecursiveMode)> {
        project
            .ancestors()
            .skip(1)
            .map(|parent| AbsolutePath::from(parent.join(DOT_CARGO_DIR)))
            .filter(|dir| dir.is_dir())
            .map(|dir| (dir.to_path_buf(), RecursiveMode::NonRecursive))
            .collect()
    }

    #[test]
    fn registering_uncovered_project_adds_filtered_folder_watches() {
        let (watch_tx, watch_rx) = channel::unbounded();
        let temp = tempfile::tempdir().expect("tempdir");
        let parent = parent_with_cargo_config(&temp);
        let project_dir = AbsolutePath::from(parent.join("project"));
        std::fs::create_dir_all(&project_dir).expect("mkdir project");
        test_support::init_git_repo(&project_dir);
        watch_tx
            .send(WatcherMsg::Register(WatchRequest {
                project_label: project_dir.display().to_string(),
                abs_path:      project_dir.clone(),
                repo_root:     Some(project_dir.clone()),
            }))
            .expect("send register");
        let mut state = WatcherLoopState::new();
        let mut watcher = RecordingWatcher::new_for_test();
        let watched_handle = Arc::clone(&watcher.watched);
        let mut registered_roots = RegisteredRoots::default();

        let _ = drain_watch_messages(&watch_rx, &mut state, &mut watcher, &mut registered_roots);

        let recorded = watched_handle
            .lock()
            .expect("recording watcher lock")
            .clone();
        let mut expected = roots::watch_directories(&project_dir, &WatchSkipSet::default())
            .into_iter()
            .map(|path| (path.to_path_buf(), RecursiveMode::NonRecursive))
            .collect::<Vec<_>>();
        expected.extend(parent_cargo_watches(&project_dir));
        assert_eq!(recorded, expected);
        assert!(registered_roots.covers(&project_dir));
        assert!(state.projects.contains_key(&project_dir));
    }

    #[test]
    fn registering_covered_project_skips_extra_watch_root() {
        let (watch_tx, watch_rx) = channel::unbounded();
        let temp = tempfile::tempdir().expect("tempdir");
        let parent = parent_with_cargo_config(&temp);
        let root_dir = AbsolutePath::from(parent.join("covered"));
        let project_dir = AbsolutePath::from(root_dir.join("project"));
        std::fs::create_dir_all(&project_dir).expect("mkdir project");
        test_support::init_git_repo(&project_dir);
        watch_tx
            .send(WatcherMsg::Register(WatchRequest {
                project_label: project_dir.display().to_string(),
                abs_path:      project_dir.clone(),
                repo_root:     Some(project_dir.clone()),
            }))
            .expect("send register");
        let mut state = WatcherLoopState::new();
        let mut watcher = RecordingWatcher::new_for_test();
        let watched_handle = Arc::clone(&watcher.watched);
        let mut registered_roots = RegisteredRoots::from_dirs(vec![root_dir]);

        let _ = drain_watch_messages(&watch_rx, &mut state, &mut watcher, &mut registered_roots);

        let recorded = watched_handle
            .lock()
            .expect("recording watcher lock")
            .clone();
        assert_eq!(recorded, parent_cargo_watches(&project_dir));
        assert!(registered_roots.covers(&project_dir));
        assert!(state.projects.contains_key(&project_dir));
    }

    #[test]
    fn spawn_watcher_thread_keeps_watcher_guard_alive_until_shutdown() {
        /// Drop-signalling wrapper around a `NoopWatcher`. The loop
        /// now requires `impl Watcher` (Step 7b integration), so we
        /// delegate the trait to the inner watcher and use Drop on
        /// the outer type to prove the guard outlives the thread.
        struct DropSignal {
            flag:              Arc<AtomicBool>,
            inner:             NoopWatcher,
            registration_path: AbsolutePath,
            registration_tx:   mpsc::Sender<()>,
            resume_rx:         StdReceiver<()>,
        }

        impl Drop for DropSignal {
            fn drop(&mut self) { self.flag.store(true, Ordering::SeqCst); }
        }

        impl Watcher for DropSignal {
            fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self>
            where
                Self: Sized,
            {
                // DropSignal is constructed by test code; the trait's
                // factory constructor isn't exercised here but needs
                // to exist to satisfy the trait.
                Err(notify::Error::generic(
                    "DropSignal::new should not be called in tests",
                ))
            }

            fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
                if path == self.registration_path.as_path() {
                    let _ = self.registration_tx.send(());
                    let _ = self.resume_rx.recv();
                }
                self.inner.watch(path, mode)
            }

            fn unwatch(&mut self, path: &Path) -> notify::Result<()> { self.inner.unwatch(path) }

            fn configure(&mut self, config: Config) -> notify::Result<bool> {
                self.inner.configure(config)
            }

            fn kind() -> WatcherKind
            where
                Self: Sized,
            {
                WatcherKind::NullWatcher
            }
        }

        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (registration_tx, registration_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let watch_root = tempfile::tempdir().expect("watch root");
        let watcher_guard = DropSignal {
            flag: std::sync::Arc::clone(&dropped),
            inner: NoopWatcher,
            registration_path: AbsolutePath::from(watch_root.path()),
            registration_tx,
            resume_rx,
        };
        let (watch_tx, watch_rx) = channel::unbounded();
        let (notify_tx, notify_rx) = mpsc::channel();
        let (background_tx, _) = channel::unbounded();
        // `HttpClient::new_without_github_auth_for_test` makes the guard-lifetime test depend on
        // `registration_rx`, avoiding GitHub credentials and the external gh auth token subprocess.
        let client = HttpClient::new_without_github_auth_for_test(
            test_support::test_runtime().handle().clone(),
        )
        .expect("http client");

        watch_tx
            .send(WatcherMsg::Register(WatchRequest {
                project_label: "watcher lifetime".to_string(),
                abs_path:      AbsolutePath::from(watch_root.path()),
                repo_root:     None,
            }))
            .expect("queue registration before watcher starts");
        let client_for_dispatch = client.clone();
        let watcher_thread = spawn_watcher_thread(
            WatcherLoopStartup {
                registration: WatchRegistration::PerFolder,
                cargo_home: CargoHome::Unavailable,
                watch_roots: Vec::new(),
                background_tx,
                source_measurements: Arc::default(),
                non_rust: NonRustInclusion::Exclude,
                exclude_dirs: ExcludeDirs::default(),
                client,
                lint_runtime: None,
                metadata_dispatch: test_metadata_dispatch(&client_for_dispatch),
            },
            watch_rx,
            notify_rx,
            watcher_guard,
        );

        // `registration_rx` receives the signal from dynamic registration inside `watcher_loop`.
        wait_for_completion(&registration_rx);
        assert!(
            !dropped.load(std::sync::atomic::Ordering::SeqCst),
            "watcher guard dropped before watcher thread shutdown"
        );

        drop(notify_tx);
        drop(watch_tx);
        drop(resume_tx);
        watcher_thread.join().expect("watcher thread exits");
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "watcher guard should drop after watcher thread exits"
        );
    }

    fn wait_for_completion<T>(rx: &StdReceiver<T>) {
        rx.recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|_| panic!("timed out waiting for background completion"));
    }

    fn collect_messages_until(
        rx: &Receiver<BackgroundMsg>,
        predicate: impl Fn(&BackgroundMsg) -> bool,
    ) -> Vec<BackgroundMsg> {
        collect_messages_until_with_timeout(rx, Duration::from_secs(1), predicate)
    }

    fn collect_messages_until_with_timeout(
        rx: &Receiver<BackgroundMsg>,
        timeout: Duration,
        predicate: impl Fn(&BackgroundMsg) -> bool,
    ) -> Vec<BackgroundMsg> {
        let first = rx
            .recv_timeout(timeout)
            .unwrap_or_else(|_| panic!("timed out waiting for background message"));
        let started = Instant::now();
        let mut messages = vec![first];
        while !messages.iter().any(&predicate) {
            let remaining = timeout.saturating_sub(started.elapsed());
            let next = rx
                .recv_timeout(remaining)
                .unwrap_or_else(|_| panic!("timed out waiting for expected background message"));
            messages.push(next);
        }
        messages
    }

    // ── project_level_dir ────────────────────────────────────────────

    #[test]
    fn project_level_dir_handles_synthetic_path_forms() {
        struct Case {
            name:        &'static str,
            watch_roots: &'static [&'static str],
            parents:     &'static [&'static str],
            event:       &'static str,
            expected:    Option<&'static str>,
        }

        let cases = [
            Case {
                name:        "sibling of known project",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/rust"],
                event:       "/home/user/rust/bevy_style_fix/src/main.rs",
                expected:    Some("/home/user/rust/bevy_style_fix"),
            },
            Case {
                name:        "direct child of scan root",
                watch_roots: &["/home/user/rust"],
                parents:     &[],
                event:       "/home/user/rust/new_project/Cargo.toml",
                expected:    Some("/home/user/rust/new_project"),
            },
            Case {
                name:        "event is new directory itself",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/rust"],
                event:       "/home/user/rust/new_wt",
                expected:    Some("/home/user/rust/new_wt"),
            },
            Case {
                name:        "deeply nested event resolves to project dir",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/rust"],
                event:       "/home/user/rust/cargo-port_wt/src/tui/render.rs",
                expected:    Some("/home/user/rust/cargo-port_wt"),
            },
            Case {
                name:        "event at scan root probes the root",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/rust"],
                event:       "/home/user",
                expected:    Some("/home/user"),
            },
            Case {
                name:        "event outside scan root returns none",
                watch_roots: &["/home/user/rust"],
                parents:     &[],
                event:       "/tmp/other/file.rs",
                expected:    None,
            },
            Case {
                name:        "multiple parent levels rust",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/code/rust", "/home/user/code/python"],
                event:       "/home/user/code/rust/new_crate/src/lib.rs",
                expected:    Some("/home/user/code/rust/new_crate"),
            },
            Case {
                name:        "multiple parent levels python",
                watch_roots: &["/home/user"],
                parents:     &["/home/user/code/rust", "/home/user/code/python"],
                event:       "/home/user/code/python/new_pkg/setup.py",
                expected:    Some("/home/user/code/python/new_pkg"),
            },
            Case {
                name:        "synthetic path resolves to scan root child",
                watch_roots: &["/home/user"],
                parents:     &[],
                event:       "/home/user/rust/bevy/src/lib.rs",
                expected:    Some("/home/user/rust"),
            },
        ];

        for case in cases {
            let watch_roots: Vec<AbsolutePath> = case
                .watch_roots
                .iter()
                .map(|r| AbsolutePath::from((*r).to_string()))
                .collect();
            let parents = case
                .parents
                .iter()
                .map(|p| AbsolutePath::from((*p).to_string()))
                .collect();
            let event = project::normalize_test_path(Path::new(case.event));
            let result = probe::project_level_dir(&event, &watch_roots, &parents);
            let expected =
                case.expected
                    .map_or(ProjectDirectorySearch::NoDiscoveryCandidate, |e| {
                        ProjectDirectorySearch::Candidate(AbsolutePath::from(
                            project::normalize_test_path(Path::new(e)),
                        ))
                    });
            assert_eq!(result, expected, "{}", case.name);
        }
    }

    /// Filesystem markers (`Cargo.toml`) are detected regardless of
    /// whether `project_parents` is empty or populated.
    #[test]
    fn project_level_dir_finds_filesystem_markers() {
        struct Case {
            name:     &'static str,
            parents:  HashSet<AbsolutePath>,
            event:    AbsolutePath,
            expected: AbsolutePath,
        }

        let tmp = tempfile::tempdir().expect("failed to create tempdir");
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_dir = tmp.path().join("rust").join("new_project");
        let unknown_parent_project = tmp.path().join("python").join("new_thing");
        let workspace_root = tmp.path().join("rust").join("bevy_brp_test");
        let member_dir = workspace_root.join("extras");

        std::fs::create_dir_all(&project_dir).expect("create dirs");
        std::fs::write(project_dir.join("Cargo.toml"), b"[package]").expect("write Cargo.toml");
        std::fs::create_dir_all(&unknown_parent_project).expect("create dirs");
        std::fs::write(unknown_parent_project.join("Cargo.toml"), b"[package]")
            .expect("write Cargo.toml");
        std::fs::create_dir_all(member_dir.join("src")).expect("create member dirs");
        std::fs::write(
            workspace_root.join("Cargo.toml"),
            b"[workspace]\nmembers=[\"extras\"]",
        )
        .expect("write workspace Cargo.toml");
        std::fs::write(
            member_dir.join("Cargo.toml"),
            b"[package]\nname=\"extras\"\nversion=\"0.1.0\"",
        )
        .expect("write member Cargo.toml");

        let cases = [
            Case {
                name:     "finds cargo toml under empty parents",
                parents:  HashSet::new(),
                event:    AbsolutePath::from(project_dir.join("src/main.rs")),
                expected: AbsolutePath::from(project_dir.clone()),
            },
            Case {
                name:     "finds project in unknown parent via filesystem",
                parents:  HashSet::from([AbsolutePath::from(tmp.path().join("rust"))]),
                event:    AbsolutePath::from(unknown_parent_project.join("src/lib.rs")),
                expected: AbsolutePath::from(unknown_parent_project.clone()),
            },
            Case {
                name:     "nested workspace member resolves to workspace root",
                parents:  HashSet::from([AbsolutePath::from(tmp.path().join("rust"))]),
                event:    AbsolutePath::from(member_dir.join("src/lib.rs")),
                expected: AbsolutePath::from(workspace_root),
            },
        ];

        for case in cases {
            let result = probe::project_level_dir(&case.event, &watch_roots, &case.parents);
            assert_eq!(
                result,
                ProjectDirectorySearch::Candidate(case.expected),
                "{}",
                case.name
            );
        }
    }

    // ── handle_event ─────────────────────────────────────────────────

    fn make_project_entry(project_label: &str, abs_path: &Path) -> (AbsolutePath, ProjectEntry) {
        (
            AbsolutePath::from(abs_path),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                project_label.to_string(),
                abs_path:             AbsolutePath::from(abs_path),
                repo_root:            None,
                git_dir:              None,
                common_git_dir:       None,
            },
        )
    }

    fn event_with_path(path: &AbsolutePath) -> Event {
        Event {
            kind:  EventKind::Any,
            paths: vec![path.to_path_buf()],
            attrs: notify::event::EventAttributes::default(),
        }
    }

    #[allow(
        clippy::type_complexity,
        reason = "test fixture returning multiple setup values"
    )]
    fn repo_with_member_event_context(
        tmp: &TempDir,
    ) -> (
        AbsolutePath,
        AbsolutePath,
        HashMap<AbsolutePath, ProjectEntry>,
        Vec<AbsolutePath>,
        HashSet<AbsolutePath>,
        HashSet<AbsolutePath>,
    ) {
        let project_dir = tmp.path().join("my_project");
        std::fs::create_dir_all(&project_dir).expect("create project dir");
        std::fs::write(project_dir.join("Cargo.toml"), b"[package]")
            .expect("write project Cargo.toml");
        test_support::init_git_repo(&project_dir);
        let member_dir = project_dir.join("crates").join("member");
        std::fs::create_dir_all(&member_dir).expect("create member dir");
        std::fs::write(member_dir.join("Cargo.toml"), b"[package]")
            .expect("write member Cargo.toml");

        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(project_dir.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/my_project".to_string(),
                abs_path:             AbsolutePath::from(project_dir.clone()),
                repo_root:            Some(AbsolutePath::from(project_dir.clone())),
                git_dir:              Some(AbsolutePath::from(project_dir.join(".git"))),
                common_git_dir:       Some(AbsolutePath::from(project_dir.join(".git"))),
            },
        );
        projects.insert(
            AbsolutePath::from(member_dir.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/my_project/crates/member".to_string(),
                abs_path:             AbsolutePath::from(member_dir.clone()),
                repo_root:            Some(AbsolutePath::from(project_dir.clone())),
                git_dir:              Some(AbsolutePath::from(project_dir.join(".git"))),
                common_git_dir:       Some(AbsolutePath::from(project_dir.join(".git"))),
            },
        );

        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        (
            AbsolutePath::from(project_dir),
            AbsolutePath::from(member_dir),
            projects,
            watch_roots,
            project_parents,
            discovered,
        )
    }

    fn assert_single_git_probe(
        messages: &mut Vec<BackgroundMsg>,
        background_rx: &Receiver<BackgroundMsg>,
        project_dir: &AbsolutePath,
    ) {
        messages.extend(background_rx.try_iter());
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(message,
            BackgroundMsg::RepoInfo { path, .. } if *path == *project_dir))
                .count(),
            1,
            "one event must probe the repository once"
        );
        assert_eq!(
            messages
                .iter()
                .filter(|message| matches!(message,
            BackgroundMsg::CheckoutInfo { path, .. } if *path == *project_dir))
                .count(),
            1,
            "one event must probe the checkout once"
        );
    }

    fn assert_repo_git_fast_path(event_rel_path: &str, context: &str) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (project_dir, _, projects, watch_roots, project_parents, discovered) =
            repo_with_member_event_context(&tmp);
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, background_rx) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let (git_done_tx, git_done_rx) = mpsc::channel();

        events::handle_event(
            &project_dir.join(event_rel_path),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        let first_messages = background_rx.len();
        events::handle_event(
            &project_dir.join(event_rel_path),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );
        assert_eq!(
            background_rx.len(),
            first_messages,
            "one burst repeated the immediate Git probes"
        );

        let git_limit = Arc::new(tokio::sync::Semaphore::new(1));
        refresh::fire_git_updates(
            test_support::test_runtime().handle(),
            &git_limit,
            &git_done_tx,
            &background_tx,
            &projects,
            &mut pending_git,
        );
        git_done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("Git refresh completed");
        let mut messages = collect_messages_until(
            &background_rx,
            |msg| matches!(msg, BackgroundMsg::CheckoutInfo { path, .. } | BackgroundMsg::RepoInfo { path, .. } if *path == *project_dir),
        );

        assert_single_git_probe(&mut messages, &background_rx, &project_dir);
        let mut got_root_git_info = false;
        for msg in &messages {
            if matches!(msg, BackgroundMsg::CheckoutInfo { path, .. } | BackgroundMsg::RepoInfo { path, .. } if *path == *project_dir)
            {
                got_root_git_info = true;
            }
        }

        assert!(got_root_git_info, "{context}");
        assert!(pending_disk.is_empty(), "{context}");
        assert!(
            pending_git.contains_key(project_dir.join(".git").as_path()),
            "{context}"
        );
        assert!(pending_new.is_empty(), "{context}");
        let key = AbsolutePath::from(project_dir.join(".git"));
        refresh::handle_git_completion(&mut pending_git, &key, &WatcherConfig::default());
        events::handle_event(
            &project_dir.join(event_rel_path),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );
        refresh::fire_git_updates(
            test_support::test_runtime().handle(),
            &git_limit,
            &git_done_tx,
            &background_tx,
            &projects,
            &mut pending_git,
        );
        git_done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("later Git refresh completed");
        assert_eq!(
            background_rx
                .try_iter()
                .filter(|message| matches!(message,
            BackgroundMsg::CheckoutInfo { path, .. } if *path == *project_dir))
                .count(),
            1,
            "a later change must refresh the checkout"
        );
    }

    #[allow(
        clippy::type_complexity,
        reason = "test fixture returning multiple setup values"
    )]
    fn worktree_git_event_context(
        tmp: &TempDir,
    ) -> (
        AbsolutePath,
        AbsolutePath,
        HashMap<AbsolutePath, ProjectEntry>,
        Vec<AbsolutePath>,
        HashSet<AbsolutePath>,
        HashSet<AbsolutePath>,
    ) {
        let wt_git_dir = tmp
            .path()
            .join("main_repo_git")
            .join("worktrees")
            .join("wt");
        std::fs::create_dir_all(&wt_git_dir).expect("create worktree git dir");
        let common_git_dir = tmp.path().join("main_repo_git");
        std::fs::create_dir_all(common_git_dir.join("refs").join("heads"))
            .expect("create common refs dir");

        let wt_root = tmp.path().join("main_repo_style_fix");
        std::fs::create_dir_all(&wt_root).expect("create worktree root");
        std::fs::write(wt_root.join("Cargo.toml"), b"[package]")
            .expect("write worktree Cargo.toml");
        std::fs::write(
            wt_root.join(".git"),
            format!("gitdir: {}\n", wt_git_dir.display()),
        )
        .expect("write .git file");
        std::fs::write(wt_git_dir.join("commondir"), "../..").expect("write commondir");

        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(wt_root.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/main_repo_style_fix".to_string(),
                abs_path:             AbsolutePath::from(wt_root.clone()),
                repo_root:            Some(AbsolutePath::from(wt_root.clone())),
                git_dir:              Some(AbsolutePath::from(wt_git_dir.clone())),
                common_git_dir:       Some(AbsolutePath::from(common_git_dir)),
            },
        );
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        (
            AbsolutePath::from(wt_root),
            AbsolutePath::from(wt_git_dir),
            projects,
            watch_roots,
            project_parents,
            discovered,
        )
    }

    #[test]
    fn known_project_event_goes_to_pending_disk() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bevy_dir = tmp.path().join("rust").join("bevy");
        std::fs::create_dir_all(&bevy_dir).expect("create bevy dir");
        std::fs::write(bevy_dir.join("Cargo.toml"), b"[package]").expect("write Cargo.toml");
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry("~/rust/bevy", &bevy_dir);
        projects.insert(key, entry);
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path().join("rust"))]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &bevy_dir.join("src").join("lib.rs"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        watch_test_support::assert_pending_disk(&pending_disk, "~/rust/bevy");
        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    #[test]
    fn tracked_file_edit_and_revert_refresh_git_status() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_dir = tmp.path().join("demo");
        watch_test_support::write_tracked_file(&project_dir, "fn main() {}\n");
        test_support::init_git_repo(&project_dir);

        let projects = watch_test_support::tracked_file_projects(&project_dir);
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        let event_context = watch_test_support::tracked_file_event_context(
            &watch_roots,
            &projects,
            &project_parents,
            &discovered,
        );
        let (background_tx, background_rx) = channel::unbounded();
        let (git_done_tx, git_done_rx) = mpsc::channel();
        let git_limit = Arc::new(tokio::sync::Semaphore::new(1));

        let run_refresh =
            |event_path: &Path,
             expected: GitStatus,
             pending_disk: &mut HashMap<String, WatchState>,
             pending_git: &mut HashMap<AbsolutePath, WatchState>,
             pending_new: &mut HashMap<AbsolutePath, Instant>| {
                events::handle_event(
                    event_path,
                    &event_context,
                    &background_tx,
                    pending_disk,
                    pending_git,
                    pending_new,
                );
                let past = Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .expect("1s subtraction should not underflow");
                let project_git_dir = project_dir.join(".git");
                let Some(WatchState::Pending {
                    debounce_deadline,
                    max_deadline,
                    ..
                }) = pending_git.get_mut(project_git_dir.as_path())
                else {
                    panic!("expected pending git refresh for tracked file event");
                };
                *debounce_deadline = past;
                *max_deadline = past;
                refresh::fire_git_updates(
                    test_support::test_runtime().handle(),
                    &git_limit,
                    &git_done_tx,
                    &background_tx,
                    &projects,
                    pending_git,
                );
                // `collect_messages_until_with_timeout` allows 30 seconds for the real git status
                // subprocess: Windows process spawning under parallel suite load makes the
                // one-second default flaky.
                let messages = collect_messages_until_with_timeout(
                    &background_rx,
                    Duration::from_secs(30),
                    |msg| matches!(msg, BackgroundMsg::CheckoutInfo { path, .. } if *path == *project_dir),
                );
                let git_msg = messages
                    .into_iter()
                    .find_map(|msg| match msg {
                        BackgroundMsg::CheckoutInfo { path, info }
                            if path.as_path() == project_dir.as_path() =>
                        {
                            Some(info)
                        },
                        _ => None,
                    })
                    .expect("git info message for project");
                assert_eq!(git_msg.status, expected);
                let repo_root = git_done_rx
                    .recv_timeout(Duration::from_secs(30))
                    .expect("git refresh completion");
                refresh::handle_git_completion(pending_git, &repo_root, &WatcherConfig::default());
            };

        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        watch_test_support::write_tracked_file(
            &project_dir,
            "fn main() { println!(\"changed\"); }\n",
        );
        run_refresh(
            &project_dir.join("src").join("main.rs"),
            Modified,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        watch_test_support::write_tracked_file(&project_dir, "fn main() {}\n");
        run_refresh(
            &project_dir.join("src").join("main.rs"),
            Clean,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );
    }

    #[test]
    fn target_event_refreshes_project_metadata() {
        let project_root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(project_root.path().join("examples")).expect("create examples dir");
        std::fs::write(
            project_root.path().join("Cargo.toml"),
            r#"[package]
    name = "demo"
    version = "0.1.0"
    edition = "2024"
    "#,
        )
        .expect("write Cargo.toml");
        std::fs::write(
            project_root.path().join("examples").join("new_target.rs"),
            "fn main() {}\n",
        )
        .expect("write example");

        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry("~/rust/demo", project_root.path());
        projects.insert(key, entry);
        let watch_roots = vec![AbsolutePath::from(project_root.path())];
        let project_parents = HashSet::new();
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, background_rx) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &project_root.path().join("examples").join("new_target.rs"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );
        let BackgroundMsg::ProjectRefreshed { item: refreshed } = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("project refresh message")
        else {
            panic!("unexpected background message");
        };
        assert_eq!(refreshed.path(), project_root.path());
        // Step 3b retirement: the refreshed `Package`'s `Cargo` no
        // longer carries hand-parsed example data — that flows from
        // the authoritative `cargo metadata` result. The contract
        // pinned here is the refresh-emission pattern (a `Package`
        // arriving on `BackgroundMsg::ProjectRefreshed` for the
        // watched root), not the derived target counts.
        assert!(matches!(refreshed, RootItem::Rust(RustProject::Package(_))));
        watch_test_support::assert_pending_disk(&pending_disk, "~/rust/demo");
        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    #[test]
    fn git_exclude_event_refreshes_git_immediately() {
        assert_repo_git_fast_path(
            ".git/info/exclude",
            "exclude edits should bypass disk queue and keep the repo refresh queued for children",
        );
    }

    #[test]
    fn git_internal_noise_is_ignored() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_dir = tmp.path().join("my_project");
        std::fs::create_dir_all(project_dir.join(".git").join("objects")).expect("create git dir");

        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(project_dir.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/my_project".to_string(),
                abs_path:             AbsolutePath::from(project_dir.clone()),
                repo_root:            Some(AbsolutePath::from(project_dir.clone())),
                git_dir:              Some(AbsolutePath::from(project_dir.join(".git"))),
                common_git_dir:       Some(AbsolutePath::from(project_dir.join(".git"))),
            },
        );
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        for relative in [
            ".git/objects/pack.tmp",
            ".git/index.lock",
            ".git/refs/heads/main.lock",
            ".git/logs/HEAD.lock",
        ] {
            MANIFEST_PROBES.with(|probes| probes.set(0));
            events::handle_event(
                &project_dir.join(relative),
                &event_context,
                &background_tx,
                &mut pending_disk,
                &mut pending_git,
                &mut pending_new,
            );

            MANIFEST_PROBES.with(|probes| assert_eq!(probes.get(), 0, "{relative}"));
            assert!(pending_disk.is_empty(), "{relative}");
            assert!(pending_git.is_empty(), "{relative}");
            assert!(pending_new.is_empty(), "{relative}");
            for entry in projects.values() {
                let classification =
                    events::classify_project_git_event(&project_dir.join(relative), entry);
                assert_eq!(
                    classification.manifest_probes, 0,
                    "{relative} probed an unrelated manifest"
                );
            }
        }
    }

    #[test]
    fn git_index_event_refreshes_git_path_immediately() {
        assert_repo_git_fast_path(
            ".git/index",
            "index writes should refresh path state without a full GitInfo refresh",
        );
    }

    /// Worktree projects have `.git` as a file (not a directory) that
    /// points to a git dir elsewhere. Commit events fire under that
    /// real git dir, not under `repo_root/.git`. Verify the watcher
    /// recognises these events and enqueues a git refresh.
    #[test]
    fn worktree_index_event_enqueues_git_refresh() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        std::fs::write(wt_git_dir.join("HEAD"), "ref: refs/heads/wt-branch\n").expect("write HEAD");
        std::fs::write(wt_git_dir.join("index"), "fake-index").expect("write index");
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        // `events::handle_event` receives a commit's index write under `wt_git_dir`, the real
        // directory rather than the worktree root's .git file.
        events::handle_event(
            &wt_git_dir.join("index"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // The worktree project's `common_git_dir` is the shared parent's
        // `.git` (set up as `tmp/main_repo_git` in the fixture), so
        // `pending_git` is keyed on that path, not on `wt_root`.
        let common_git_dir = tmp.path().join("main_repo_git");
        assert!(
            pending_git.contains_key(common_git_dir.as_path()),
            "worktree index event should enqueue a git refresh for the worktree project"
        );
    }

    #[test]
    fn worktree_logs_head_event_enqueues_git_refresh() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        let logs_head = wt_git_dir.join("logs").join("HEAD");
        std::fs::create_dir_all(logs_head.parent().expect("logs dir")).expect("create logs dir");
        std::fs::write(&logs_head, "old..new commit message\n").expect("write logs/HEAD");
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &logs_head,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // The worktree project's `common_git_dir` is the shared parent's
        // `.git` (set up as `tmp/main_repo_git` in the fixture), so
        // `pending_git` is keyed on that path, not on `wt_root`.
        let common_git_dir = tmp.path().join("main_repo_git");
        assert!(
            pending_git.contains_key(common_git_dir.as_path()),
            "worktree logs/HEAD updates should enqueue a git refresh for the worktree project"
        );
    }

    #[test]
    fn worktree_noise_under_real_git_dir_is_ignored() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        // `events::handle_event` must leave `pending_git` and `pending_disk` empty for
        // objects/pack.tmp beneath `wt_git_dir`.
        events::handle_event(
            &wt_git_dir.join("objects").join("pack.tmp"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(
            pending_git.is_empty(),
            "objects noise should not enqueue git refresh"
        );
        assert!(
            pending_disk.is_empty(),
            "objects noise should not enqueue disk refresh"
        );
    }

    #[test]
    fn worktree_common_branch_ref_event_enqueues_full_git_refresh() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, _wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        let common_git_dir = tmp.path().join("main_repo_git");
        let branch_ref = common_git_dir.join("refs").join("heads").join("wt-branch");
        std::fs::write(&branch_ref, "deadbeef\n").expect("write branch ref");
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &branch_ref,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // The worktree project's `common_git_dir` is the shared parent's
        // `.git`, so `pending_git` is keyed on that path, not on `wt_root`.
        assert!(
            matches!(
                pending_git.get(common_git_dir.as_path()),
                Some(WatchState::Pending { .. })
            ),
            "shared branch ref writes should enqueue a git refresh for linked worktrees"
        );
    }

    #[test]
    fn shared_common_git_dir_event_refreshes_all_projects() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (common_git_dir, projects) = shared_git_repo(&tmp);

        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        let branch_ref = common_git_dir.join("refs").join("heads").join("style_fix");
        std::fs::write(&branch_ref, "deadbeef\n").expect("write branch ref");

        events::handle_event(
            &branch_ref,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // pending_git is keyed on `common_git_dir` so primary + linked
        // siblings collapse into a single pending refresh (the spawn
        // then fans out to both via `affected`).
        assert!(
            pending_git.contains_key(common_git_dir.as_path()),
            "shared common_git_dir should be enqueued for git refresh"
        );
        assert_eq!(
            pending_git.len(),
            1,
            "primary + linked sibling should dedup to one pending entry"
        );
        // Verify both projects would be picked up by `fire_git_updates`'s
        // affected filter for this key.
        let affected_count = projects
            .values()
            .filter(|entry| {
                refresh::git_refresh_key(entry).as_deref() == Some(common_git_dir.as_path())
            })
            .count();
        assert_eq!(affected_count, 2, "both projects affected by shared event");
        let key = AbsolutePath::from(common_git_dir.as_path());
        assert_eq!(refresh::requested_git_checkouts(&projects, &key).len(), 2);
        let main_root = tmp.path().join("main_repo");
        let wt_root = tmp.path().join("main_repo_style_fix");
        let both_full = vec![
            (main_root, GitRefreshScope::Full),
            (wt_root.clone(), GitRefreshScope::Full),
        ];
        // With no `HEAD` file to read, each event requests the full probe.
        for (event_path, expected) in [
            (
                common_git_dir.join("worktrees/style_fix/index"),
                vec![(wt_root, GitRefreshScope::Full)],
            ),
            (common_git_dir.join("info/exclude"), both_full.clone()),
            (common_git_dir.join("HEAD"), both_full.clone()),
            (branch_ref.clone(), both_full),
        ] {
            assert_git_refresh_checkouts(
                &event_context,
                &background_tx,
                &event_path,
                &key,
                &expected,
            );
        }
    }

    #[test]
    fn branch_ref_event_runs_git_status_only_for_checkouts_on_that_branch() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (common_git_dir, projects) = shared_git_repo(&tmp);
        let wt_git_dir = common_git_dir.join("worktrees").join("style_fix");
        std::fs::write(common_git_dir.join("HEAD"), "ref: refs/heads/main\n")
            .expect("write main HEAD");
        std::fs::write(wt_git_dir.join("HEAD"), "ref: refs/heads/style_fix\n")
            .expect("write worktree HEAD");

        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let key = AbsolutePath::from(common_git_dir.as_path());
        let main_root = tmp.path().join("main_repo");
        let wt_root = tmp.path().join("main_repo_style_fix");
        let main = |scope| (main_root.clone(), scope);
        let wt = |scope| (wt_root.clone(), scope);
        // The worktree reads its reflogs from its own Git dir, so it ignores the primary reflogs.
        for (event_path, expected) in [
            (
                common_git_dir.join("refs/heads/style_fix"),
                vec![main(GitRefreshScope::RefsOnly), wt(GitRefreshScope::Full)],
            ),
            (
                common_git_dir.join("refs/heads/main"),
                vec![main(GitRefreshScope::Full), wt(GitRefreshScope::RefsOnly)],
            ),
            (
                common_git_dir.join("refs/heads/style"),
                vec![
                    main(GitRefreshScope::RefsOnly),
                    wt(GitRefreshScope::RefsOnly),
                ],
            ),
            (
                common_git_dir.join("logs/refs/heads/style_fix"),
                vec![main(GitRefreshScope::RefsOnly)],
            ),
            (
                common_git_dir.join("logs/refs/heads/main"),
                vec![main(GitRefreshScope::Full)],
            ),
            (
                common_git_dir.join("refs/remotes/origin/main"),
                vec![
                    main(GitRefreshScope::RefsOnly),
                    wt(GitRefreshScope::RefsOnly),
                ],
            ),
            (
                common_git_dir.join("packed-refs"),
                vec![main(GitRefreshScope::Full), wt(GitRefreshScope::Full)],
            ),
        ] {
            assert_git_refresh_checkouts(
                &event_context,
                &background_tx,
                &event_path,
                &key,
                &expected,
            );
        }

        // An event can name the folder that holds the branch of `HEAD`.
        std::fs::write(common_git_dir.join("HEAD"), "ref: refs/heads/team/main\n")
            .expect("write main HEAD");
        assert_git_refresh_checkouts(
            &event_context,
            &background_tx,
            &common_git_dir.join("refs/heads/team"),
            &key,
            &[main(GitRefreshScope::Full), wt(GitRefreshScope::RefsOnly)],
        );
    }

    /// A primary checkout `main_repo` and its linked worktree `main_repo_style_fix`,
    /// with no `HEAD` files. Returns the common Git dir and both project entries.
    fn shared_git_repo(tmp: &TempDir) -> (PathBuf, HashMap<AbsolutePath, ProjectEntry>) {
        let common_git_dir = tmp.path().join("main_repo").join(".git");
        std::fs::create_dir_all(common_git_dir.join("refs").join("heads"))
            .expect("create common refs dir");

        let main_root = tmp.path().join("main_repo");
        std::fs::write(main_root.join("Cargo.toml"), b"[package]").expect("write main Cargo.toml");
        let wt_git_dir = common_git_dir.join("worktrees").join("style_fix");
        std::fs::create_dir_all(&wt_git_dir).expect("create worktree git dir");
        let wt_root = tmp.path().join("main_repo_style_fix");
        std::fs::create_dir_all(&wt_root).expect("create worktree root");
        std::fs::write(wt_root.join("Cargo.toml"), b"[package]").expect("write wt Cargo.toml");

        let projects = shared_git_projects(main_root, wt_root, &common_git_dir, wt_git_dir);
        (common_git_dir, projects)
    }

    fn shared_git_projects(
        main_root: PathBuf,
        wt_root: PathBuf,
        common_git_dir: &Path,
        wt_git_dir: PathBuf,
    ) -> HashMap<AbsolutePath, ProjectEntry> {
        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(main_root.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/main_repo".to_string(),
                abs_path:             AbsolutePath::from(main_root.clone()),
                repo_root:            Some(AbsolutePath::from(main_root)),
                git_dir:              Some(AbsolutePath::from(common_git_dir)),
                common_git_dir:       Some(AbsolutePath::from(common_git_dir)),
            },
        );
        projects.insert(
            AbsolutePath::from(wt_root.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                "~/main_repo_style_fix".to_string(),
                abs_path:             AbsolutePath::from(wt_root.clone()),
                repo_root:            Some(AbsolutePath::from(wt_root)),
                git_dir:              Some(AbsolutePath::from(wt_git_dir)),
                common_git_dir:       Some(AbsolutePath::from(common_git_dir)),
            },
        );

        projects
    }

    fn assert_git_refresh_checkouts(
        context: &EventContext<'_>,
        sender: &Sender<BackgroundMsg>,
        event_path: &Path,
        key: &AbsolutePath,
        expected: &[(PathBuf, GitRefreshScope)],
    ) {
        let mut disk = HashMap::new();
        let mut git = HashMap::new();
        let mut new = HashMap::new();
        events::handle_event(event_path, context, sender, &mut disk, &mut git, &mut new);
        let actual: HashSet<_> = refresh::requested_git_checkouts(context.projects, key)
            .into_iter()
            .collect();
        let expected: HashSet<_> = expected
            .iter()
            .map(|(path, scope)| (AbsolutePath::from(path.clone()), *scope))
            .collect();
        assert_eq!(actual, expected, "{}", event_path.display());
    }

    #[test]
    fn buffered_worktree_git_dir_event_replays_after_registration_complete() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let dispatch = WatcherDispatchContext {
            event:             event_context,
            background_tx:     &background_tx,
            lint_runtime:      None,
            metadata_dispatch: None,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let buffered = vec![event_with_path(&AbsolutePath::from(
            wt_git_dir.join("index"),
        ))];

        events::replay_buffered_events(
            &buffered,
            &dispatch,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // The worktree project's `common_git_dir` is the shared parent's
        // `.git` (set up as `tmp/main_repo_git` in the fixture), so
        // `pending_git` is keyed on that path, not on `wt_root`.
        let common_git_dir = tmp.path().join("main_repo_git");
        assert!(
            pending_git.contains_key(common_git_dir.as_path()),
            "buffered worktree git-dir events should replay through the normal classifier"
        );
        assert!(pending_new.is_empty());
    }

    #[test]
    fn buffered_worktree_common_git_event_replays_after_registration_complete() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_wt_root, _wt_git_dir, projects, watch_roots, project_parents, discovered) =
            worktree_git_event_context(&tmp);
        let common_git_dir = tmp.path().join("main_repo_git");
        let branch_ref = common_git_dir.join("refs").join("heads").join("wt-branch");
        std::fs::write(&branch_ref, "deadbeef\n").expect("write branch ref");
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let dispatch = WatcherDispatchContext {
            event:             event_context,
            background_tx:     &background_tx,
            lint_runtime:      None,
            metadata_dispatch: None,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let buffered = vec![event_with_path(&AbsolutePath::from(branch_ref))];

        events::replay_buffered_events(
            &buffered,
            &dispatch,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // The worktree project's `common_git_dir` is the shared parent's
        // `.git`, so `pending_git` is keyed on that path, not on `wt_root`.
        assert!(
            matches!(
                pending_git.get(common_git_dir.as_path()),
                Some(WatchState::Pending { .. })
            ),
            "buffered common-git-dir events should still trigger a git refresh"
        );
        assert!(pending_new.is_empty());
    }

    #[test]
    fn cache_lint_event_is_ignored_by_project_watcher() {
        let project_root = tempfile::tempdir().expect("tempdir");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_path = "~/rust/demo";
        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry(project_path, project_root.path());
        let latest_path = lint::latest_path_under(cache_dir.path(), project_root.path());
        projects.insert(key, entry);

        std::fs::create_dir_all(latest_path.parent().expect("latest file has parent"))
            .expect("create cache lint-runs dir");
        std::fs::write(
                &latest_path,
                r#"{"run_id":"run-1","started_at":"2026-03-30T14:22:01-05:00","finished_at":"2026-03-30T14:22:18-05:00","duration_ms":17000,"status":"passed","commands":[]}"#,
            )
            .expect("write latest");

        let watch_roots = vec![AbsolutePath::from(project_root.path())];
        let project_parents = HashSet::new();
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, background_rx) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &latest_path,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(background_rx.try_recv().is_err());
        assert!(pending_disk.is_empty());
        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    #[test]
    fn cache_lint_child_event_is_ignored_by_project_watcher() {
        let project_root = tempfile::tempdir().expect("tempdir");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_path = "~/rust/demo";
        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry(project_path, project_root.path());
        let latest_path = lint::latest_path_under(cache_dir.path(), project_root.path());
        let lint_cache_dir = latest_path.parent().expect("latest file has parent");
        let child_path = lint_cache_dir.join("clippy-latest.log");
        projects.insert(key, entry);

        std::fs::create_dir_all(child_path.parent().expect("child file has parent"))
            .expect("create cache lint-runs child dir");
        std::fs::write(
                &latest_path,
                r#"{"run_id":"run-1","started_at":"2026-03-30T14:22:01-05:00","finished_at":"2026-03-30T14:22:18-05:00","duration_ms":17000,"status":"failed","commands":[]}"#,
            )
            .expect("write latest");
        std::fs::write(&child_path, "warning: example\n").expect("write child file");

        let watch_roots = vec![AbsolutePath::from(project_root.path())];
        let project_parents = HashSet::new();
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, background_rx) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &child_path,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(background_rx.try_recv().is_err());
        assert!(pending_disk.is_empty());
        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    fn assert_source_event_schedules_lint_run(
        event_kind: EventKind,
        timeout: Duration,
        assertion: &str,
    ) {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        std::fs::create_dir_all(project_dir.path().join("src")).expect("create src");
        let source_path = project_dir.path().join("src/lib.rs");
        std::fs::write(&source_path, "pub fn demo() {}\n").expect("write source");

        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = crate::config::CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec!["~/rust/demo".to_string()];
        cargo_port_config.lint.commands = vec![crate::config::LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = RuntimeHandle::spawn_for_test(&cargo_port_config, background_tx.clone());
        let runtime = spawn.expect_handle();
        let request =
            RegisterProjectRequest::new("~/rust/demo", AbsolutePath::from(project_dir.path()));
        runtime.sync_projects(vec![request.clone()]);
        runtime.register_project(request);

        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry("~/rust/demo", project_dir.path());
        projects.insert(key, entry);
        let watch_roots = vec![AbsolutePath::from(project_dir.path())];
        let project_parents = HashSet::new();
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let event = Event {
            kind:  event_kind,
            paths: vec![source_path.clone()],
            attrs: notify::event::EventAttributes::default(),
        };

        events::handle_notify_event(
            &source_path,
            Some(&event),
            &event_context,
            &background_tx,
            Some(&runtime),
            None,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
            &WatcherConfig::default(),
        );

        let deadline = Instant::now() + timeout;
        let mut saw_passed = false;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus { path, status, .. })
                    if path.as_path() == project_dir.path()
                        && matches!(status, lint::LintStatus::Passed(_)) =>
                {
                    saw_passed = true;
                    break;
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    break;
                },
            }
        }

        assert!(saw_passed, "{assertion}");
        watch_test_support::assert_pending_disk(&pending_disk, "~/rust/demo");
        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    #[test]
    fn source_events_schedule_lint_run_through_main_runtime() {
        for (event_kind, timeout, assertion) in [
            (
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                SOURCE_EVENT_LINT_TIMEOUT,
                "expected watcher event to schedule a lint run",
            ),
            (
                EventKind::Any,
                SOURCE_EVENT_LINT_TIMEOUT,
                "ambiguous source file event should still schedule a lint run",
            ),
        ] {
            assert_source_event_schedules_lint_run(event_kind, timeout, assertion);
        }
    }

    #[test]
    fn registered_linked_worktree_source_event_schedules_lint_run() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let primary_dir = tmp.path().join("cargo-port");
        let linked_dir = tmp.path().join("style-fix");
        for dir in [&primary_dir, &linked_dir] {
            std::fs::create_dir_all(dir.join("src")).expect("create src");
            std::fs::write(
                dir.join("Cargo.toml"),
                "[package]\nname='demo'\nversion='0.1.0'\n",
            )
            .expect("write manifest");
        }
        let source_path = linked_dir.join("src/lib.rs");
        std::fs::write(&source_path, "pub fn demo() {}\n").expect("write source");

        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = crate::config::CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec!["cargo-port".to_string()];
        cargo_port_config.lint.commands = vec![crate::config::LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = RuntimeHandle::spawn_for_test(&cargo_port_config, background_tx.clone());
        let runtime = spawn.expect_handle();
        let request = RegisterProjectRequest::new(
            "~/rust/style-fix",
            AbsolutePath::from(linked_dir.as_path()),
        )
        .with_linked_primary_root(Some(AbsolutePath::from(primary_dir.as_path())));
        runtime.sync_projects(vec![request.clone()]);
        runtime.register_project(request);

        let (watch_tx, watch_rx) = channel::unbounded();
        watch_tx
            .send(WatcherMsg::Register(WatchRequest {
                project_label: linked_dir.display().to_string(),
                abs_path:      AbsolutePath::from(linked_dir.as_path()),
                repo_root:     Some(AbsolutePath::from(linked_dir.as_path())),
            }))
            .expect("send register");
        let mut state = WatcherLoopState::new();
        let mut watcher = NoopWatcher;
        let mut registered_roots = RegisteredRoots::from_dirs(vec![AbsolutePath::from(tmp.path())]);
        let _ = drain_watch_messages(&watch_rx, &mut state, &mut watcher, &mut registered_roots);
        let project_parents = state.project_parents.clone();
        let discovered = state.discovered.clone();
        let event_context = EventContext {
            watch_roots:     registered_roots.dirs(),
            projects:        &state.projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let event = Event {
            kind:  EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            paths: vec![source_path.clone()],
            attrs: notify::event::EventAttributes::default(),
        };

        events::handle_notify_event(
            &source_path,
            Some(&event),
            &event_context,
            &background_tx,
            Some(&runtime),
            None,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
            &WatcherConfig::default(),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_passed = false;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus { path, status, .. })
                    if path.as_path() == linked_dir.as_path()
                        && matches!(status, lint::LintStatus::Passed(_)) =>
                {
                    saw_passed = true;
                    break;
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }

        assert!(
            saw_passed,
            "linked worktree source event should run lint through the registered watcher state"
        );
        assert!(!pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    #[test]
    fn unknown_sibling_event_goes_to_pending_new() {
        let tmp = tempfile::tempdir().expect("failed to create tempdir");
        let base = tmp.path().canonicalize().expect("canonicalize tmpdir");

        // Create `new_project` because `events::handle_event` checks that the directory exists.
        let new_project = base.join("new_project");
        std::fs::create_dir_all(&new_project).expect("failed to create new_project dir");

        // Insert an existing sibling into `projects` and populate `project_parents` for
        // `events::handle_event`.
        let existing = base.join("existing_project");
        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry("~/existing_project", &existing);
        projects.insert(key, entry);
        let watch_roots = vec![AbsolutePath::from(base.clone())];
        let project_parents = HashSet::from([AbsolutePath::from(base)]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        let (background_tx, _) = channel::unbounded();
        let event_path = new_project.join("src/main.rs");
        events::handle_event(
            &event_path,
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(pending_disk.is_empty());
        assert!(pending_git.is_empty());
        assert!(pending_new.contains_key(new_project.as_path()));
    }

    #[test]
    fn replayed_event_for_already_registered_project_uses_known_project_path() {
        let tmp = tempfile::tempdir().expect("failed to create tempdir");
        let base = tmp.path().to_path_buf();
        let project_dir = base.join("existing_project");
        std::fs::create_dir_all(project_dir.join("src")).expect("create project dir");
        std::fs::write(project_dir.join("Cargo.toml"), b"[package]").expect("write Cargo.toml");

        let mut projects = HashMap::new();
        let (key, entry) = make_project_entry("~/existing_project", &project_dir);
        projects.insert(key, entry);
        let watch_roots = vec![AbsolutePath::from(base.clone())];
        let project_parents = HashSet::from([AbsolutePath::from(base)]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let dispatch = WatcherDispatchContext {
            event:             event_context,
            background_tx:     &background_tx,
            lint_runtime:      None,
            metadata_dispatch: None,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();
        let buffered = vec![event_with_path(&AbsolutePath::from(
            project_dir.join("src").join("lib.rs"),
        ))];

        events::replay_buffered_events(
            &buffered,
            &dispatch,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        watch_test_support::assert_pending_disk(&pending_disk, "~/existing_project");
        assert!(pending_new.is_empty());
    }

    #[test]
    fn already_discovered_directory_not_re_enqueued() {
        let tmp = tempfile::tempdir().expect("failed to create tempdir");
        let base = tmp.path().canonicalize().expect("canonicalize tmpdir");

        let project_dir = base.join("my_project");
        std::fs::create_dir_all(&project_dir).expect("failed to create project dir");

        let projects = HashMap::new();
        let watch_roots = vec![AbsolutePath::from(base.clone())];
        let project_parents = HashSet::from([AbsolutePath::from(base)]);
        let discovered = HashSet::from([AbsolutePath::from(project_dir.clone())]);
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        let (background_tx, _) = channel::unbounded();
        events::handle_event(
            &project_dir.join("Cargo.toml"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(pending_git.is_empty());
        assert!(pending_new.is_empty());
    }

    /// Simulates the full race: `scan_root` is two levels above projects,
    /// `project_parents` is empty (early scan), and a new project dir
    /// appears. The filesystem fallback finds `Cargo.toml` and
    /// `handle_event` enqueues the correct project directory.
    #[test]
    fn new_project_enqueued_during_early_scan() {
        let tmp = tempfile::tempdir().expect("failed to create tempdir");
        let base = tmp.path().canonicalize().expect("canonicalize tmpdir");

        // `new_wt` is two levels below `watch_roots`, with no registered sibling projects.
        let new_wt = base.join("rust").join("new_wt");
        std::fs::create_dir_all(&new_wt).expect("create dirs");
        std::fs::write(new_wt.join("Cargo.toml"), b"[package]").expect("write Cargo.toml");

        let projects = HashMap::new();
        let watch_roots = vec![AbsolutePath::from(base)];
        let project_parents = HashSet::new(); // `project_parents` is empty during early scanning.
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        events::handle_event(
            &new_wt.join("src/main.rs"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        // `pending_new` must contain `new_wt`, rather than its grandparent scan root.
        assert!(
            pending_new.contains_key(new_wt.as_path()),
            "expected pending_new to contain {}, got: {:?}",
            new_wt.display(),
            pending_new.keys().collect::<Vec<_>>()
        );
    }

    // ── resolve_include_dirs ────────────────────────────────────────

    #[test]
    fn resolve_include_dirs_cases() {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/home/user"));
        // Mirror `resolve_include_dirs`, which canonicalizes each resolved path. On
        // Windows that yields a `\\?\` verbatim prefix for directories that exist,
        // so a plain `home.join(..)` would not match.
        let resolved = |path: PathBuf| {
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            AbsolutePath::from(canonical)
        };
        let cases: Vec<(&str, Vec<String>, Vec<AbsolutePath>)> = vec![
            ("empty_returns_empty", Vec::<String>::new(), vec![]),
            (
                "relative_joins_to_home",
                vec!["rust".to_string(), ".claude".to_string()],
                vec![resolved(home.join("rust")), resolved(home.join(".claude"))],
            ),
            (
                "tilde_expands_to_home",
                vec!["~/rust".to_string(), "~/.claude".to_string()],
                vec![resolved(home.join("rust")), resolved(home.join(".claude"))],
            ),
            (
                "absolute_used_as_is",
                vec![
                    crate::project::normalize_test_path(Path::new("/opt/projects"))
                        .display()
                        .to_string(),
                ],
                vec![resolved(crate::project::normalize_test_path(Path::new(
                    "/opt/projects",
                )))],
            ),
        ];

        for (name, include_dirs, expected) in cases {
            let dirs = scan::resolve_include_dirs(&include_dirs);
            assert_eq!(dirs, expected, "{name}");
        }
    }

    fn manifest_contents(name: &str, workspace: bool) -> String {
        let workspace_section = if workspace { "\n[workspace]\n" } else { "" };
        format!(
            r#"[package]
    name = "{name}"
    version = "0.1.0"
    edition = "2024"
    {workspace_section}
    "#
        )
    }

    fn init_cargo_git_repo(dir: &Path, name: &str, workspace: bool) {
        std::fs::create_dir_all(dir.join("src")).expect("create src");
        std::fs::write(dir.join("Cargo.toml"), manifest_contents(name, workspace))
            .expect("write Cargo.toml");
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").expect("write main.rs");
        test_support::init_git_repo(dir);
    }

    fn add_git_worktree(primary_dir: &Path, worktree_dir: &Path, branch: &str) {
        let status = Command::new(test_support::git_binary())
            .args([
                "worktree",
                "add",
                worktree_dir.to_str().expect("utf-8 worktree path"),
                "-b",
                branch,
            ])
            .current_dir(primary_dir)
            .status()
            .expect("git worktree add");
        assert!(status.success(), "git worktree add should succeed");
    }

    #[derive(Clone, Copy)]
    enum GitMetadataFixture {
        Tracked,
        Untracked,
    }

    impl GitMetadataFixture {
        const fn is_tracked(self) -> bool { matches!(self, Self::Tracked) }
    }

    fn assert_disk_update_sends_only_disk_usage(
        project_name: &str,
        git_metadata: GitMetadataFixture,
        git_assertion: &str,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_dir = tmp.path().join(project_name);
        std::fs::create_dir_all(&project_dir).expect("create dir");
        if git_metadata.is_tracked() {
            test_support::init_git_repo(&project_dir);
        }

        let (tx, rx) = channel::unbounded();
        let label = format!("~/{project_name}");
        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(project_dir.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                label.clone(),
                abs_path:             AbsolutePath::from(project_dir.clone()),
                repo_root:            git_metadata
                    .is_tracked()
                    .then(|| AbsolutePath::from(project_dir.clone())),
                git_dir:              git_metadata
                    .is_tracked()
                    .then(|| AbsolutePath::from(project_dir.join(".git"))),
                common_git_dir:       git_metadata
                    .is_tracked()
                    .then(|| AbsolutePath::from(project_dir.join(".git"))),
            },
        );

        let past = Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .expect("1s subtraction should not underflow");
        let mut pending = HashMap::from([(
            label.clone(),
            WatchState::Pending {
                debounce_deadline: past,
                max_deadline:      past,
            },
        )]);

        let disk_limit = Arc::new(tokio::sync::Semaphore::new(1));
        let (disk_done_tx, disk_done_rx) = mpsc::channel();
        refresh::fire_disk_updates(
            test_support::test_runtime().handle(),
            &disk_limit,
            &disk_done_tx,
            &tx,
            &projects,
            &mut pending,
            &test_metadata_dispatch(
                &HttpClient::new_without_github_auth_for_test(
                    test_support::test_runtime().handle().clone(),
                )
                .expect("test HTTP client"),
            ),
        );
        wait_for_completion(&disk_done_rx);

        let mut got_disk = false;
        let mut got_git = false;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                BackgroundMsg::DiskUsageBatch { root_path, entries }
                    if *root_path == *project_dir
                        && entries
                            .iter()
                            .any(|(path, _)| path.as_path() == project_dir.as_path()) =>
                {
                    got_disk = true;
                },
                BackgroundMsg::CheckoutInfo { path, .. } | BackgroundMsg::RepoInfo { path, .. }
                    if *path == *project_dir =>
                {
                    got_git = true;
                },
                _ => {},
            }
        }
        assert!(got_disk, "expected DiskUsage message");
        assert!(!got_git, "{git_assertion}");
        assert!(matches!(pending.get(&label), Some(WatchState::Running)));
    }

    #[test]
    fn disk_update_sends_only_disk_usage_for_tracked_and_untracked_projects() {
        assert_disk_update_sends_only_disk_usage(
            "my_project",
            GitMetadataFixture::Tracked,
            "disk updates should no longer emit GitInfo",
        );
        assert_disk_update_sends_only_disk_usage(
            "no_git",
            GitMetadataFixture::Untracked,
            "should not send GitInfo for untracked project",
        );
    }

    #[test]
    fn disk_completion_requeues_once_when_project_changed_while_running() {
        let mut pending = HashMap::from([("~/rust/bevy".to_string(), WatchState::RunningDirty)]);

        refresh::handle_disk_completion(&mut pending, "~/rust/bevy", &WatcherConfig::default());

        watch_test_support::assert_pending_disk(&pending, "~/rust/bevy");
    }

    #[test]
    fn probe_new_package_worktree_emits_discovered_item() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let primary_dir = tmp.path().join("app");
        let linked_dir = tmp.path().join("app_test");
        init_cargo_git_repo(&primary_dir, "app", false);
        add_git_worktree(&primary_dir, &linked_dir, "test/app");

        let (background_tx, background_rx) = channel::unbounded();
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("1s subtraction should not underflow");
        let mut pending_new = HashMap::from([(AbsolutePath::from(linked_dir.clone()), past)]);
        let mut discovered = HashSet::new();

        probe::probe_new_projects(
            &background_tx,
            &mut pending_new,
            &mut discovered,
            probe::NewProjectProbeInputs {
                watcher_config:      &WatcherConfig::default(),
                source_measurements: &Arc::default(),
                non_rust:            NonRustInclusion::default(),
                exclude_dirs:        &ExcludeDirs::default(),
                client:              &crate::http::HttpClient::new_without_github_auth_for_test(
                    test_support::test_runtime().handle().clone(),
                )
                .expect("http client"),
            },
        );

        let BackgroundMsg::ProjectDiscovered { item } = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("project discovered message")
        else {
            panic!("unexpected message");
        };
        let RootItem::Rust(RustProject::Package(pkg)) = item else {
            panic!("expected package worktree item");
        };
        assert_eq!(pkg.path(), linked_dir.as_path());
        let canonical = crate::project::AbsolutePath::from(
            primary_dir.canonicalize().expect("canonical primary"),
        );
        assert_eq!(
            pkg.worktree_status(),
            &crate::project::WorktreeStatus::Linked { primary: canonical }
        );
    }

    #[test]
    fn probe_new_workspace_worktree_emits_discovered_item() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let primary_dir = tmp.path().join("obsidian_knife");
        let linked_dir = tmp.path().join("obsidian_knife_test");
        init_cargo_git_repo(&primary_dir, "obsidian_knife", true);
        add_git_worktree(&primary_dir, &linked_dir, "test/obsidian");

        let (background_tx, background_rx) = channel::unbounded();
        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("1s subtraction should not underflow");
        let mut pending_new = HashMap::from([(AbsolutePath::from(linked_dir.clone()), past)]);
        let mut discovered = HashSet::new();

        probe::probe_new_projects(
            &background_tx,
            &mut pending_new,
            &mut discovered,
            probe::NewProjectProbeInputs {
                watcher_config:      &WatcherConfig::default(),
                source_measurements: &Arc::default(),
                non_rust:            NonRustInclusion::default(),
                exclude_dirs:        &ExcludeDirs::default(),
                client:              &crate::http::HttpClient::new_without_github_auth_for_test(
                    test_support::test_runtime().handle().clone(),
                )
                .expect("http client"),
            },
        );

        let BackgroundMsg::ProjectDiscovered { item } = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("project discovered message")
        else {
            panic!("unexpected message");
        };
        let RootItem::Rust(RustProject::Workspace(ws)) = item else {
            panic!("expected workspace worktree item");
        };
        assert_eq!(ws.path(), linked_dir.as_path());
        let canonical = crate::project::AbsolutePath::from(
            primary_dir.canonicalize().expect("canonical primary"),
        );
        assert_eq!(
            ws.worktree_status(),
            &crate::project::WorktreeStatus::Linked { primary: canonical }
        );
    }

    #[test]
    fn project_refresh_normalizes_workspace_members() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_dir = tmp.path().join("bevy_brp");
        let member_dir = project_dir.join("extras");

        std::fs::create_dir_all(member_dir.join("src")).expect("create member src");
        std::fs::write(
            project_dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"extras\"]\n",
        )
        .expect("write workspace manifest");
        std::fs::write(
            member_dir.join("Cargo.toml"),
            "[package]\nname = \"extras\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write member manifest");
        std::fs::write(member_dir.join("src").join("lib.rs"), "pub fn demo() {}\n")
            .expect("write member lib");

        let (background_tx, background_rx) = channel::unbounded();
        probe::spawn_project_refresh_after(
            background_tx,
            AbsolutePath::from(project_dir),
            Duration::ZERO,
        );

        let BackgroundMsg::ProjectRefreshed { item } = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("project refreshed message")
        else {
            panic!("unexpected message");
        };
        let RootItem::Rust(RustProject::Workspace(ws)) = item else {
            panic!("expected normalized workspace refresh");
        };
        assert!(
            ws.has_members(),
            "workspace refresh should rebuild member groups, not emit a flat workspace"
        );
        assert_eq!(ws.groups()[0].members()[0].path(), member_dir.as_path());
    }

    #[test]
    fn project_refresh_emits_disk_usage_for_workspace_members() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_dir = tmp.path().join("bevy_brp");
        let member_dir = project_dir.join("extras");

        std::fs::create_dir_all(member_dir.join("src")).expect("create member src");
        std::fs::write(
            project_dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"extras\"]\n",
        )
        .expect("write workspace manifest");
        std::fs::write(
            member_dir.join("Cargo.toml"),
            "[package]\nname = \"extras\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write member manifest");
        std::fs::write(member_dir.join("src").join("lib.rs"), "pub fn demo() {}\n")
            .expect("write member lib");

        let (background_tx, background_rx) = channel::unbounded();
        probe::spawn_project_refresh_after(
            background_tx,
            AbsolutePath::from(project_dir),
            Duration::ZERO,
        );

        let _ = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("project refreshed message");
        let BackgroundMsg::DiskUsageBatch { entries, .. } = background_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("disk usage batch message")
        else {
            panic!("expected disk usage batch");
        };

        let member_bytes = entries
            .iter()
            .find(|(path, _)| **path == *member_dir)
            .map(|(_, sizes)| sizes.total)
            .expect("member disk usage entry");
        assert!(
            member_bytes > 0,
            "workspace member should receive a non-zero disk usage entry"
        );
    }

    #[derive(Clone, Copy)]
    enum RemovedWorktreeFixture {
        Package,
        Workspace,
    }

    impl RemovedWorktreeFixture {
        const fn primary_name(self) -> &'static str {
            match self {
                Self::Package => "app",
                Self::Workspace => "obsidian_knife",
            }
        }

        const fn linked_name(self) -> &'static str {
            match self {
                Self::Package => "app_test",
                Self::Workspace => "obsidian_knife_test",
            }
        }

        const fn is_workspace(self) -> bool { matches!(self, Self::Workspace) }
    }

    fn assert_removed_worktree_emits_zero_disk_usage(fixture: RemovedWorktreeFixture) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let primary_dir = tmp.path().join(fixture.primary_name());
        let linked_dir = tmp.path().join(fixture.linked_name());
        init_cargo_git_repo(&primary_dir, fixture.primary_name(), fixture.is_workspace());
        add_git_worktree(&primary_dir, &linked_dir, "test/worktree");

        let label = format!("~/{}", fixture.linked_name());
        let mut projects = HashMap::new();
        projects.insert(
            AbsolutePath::from(linked_dir.clone()),
            ProjectEntry {
                git_event_visibility: std::sync::Mutex::new(
                    crate::watcher::event_visibility_cache::GitEventVisibilityCache::default(),
                ),
                git_refresh_demand:   GitRefreshDemand::default(),
                label:                label.clone(),
                abs_path:             AbsolutePath::from(linked_dir.clone()),
                repo_root:            None,
                git_dir:              None,
                common_git_dir:       None,
            },
        );
        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        let discovered = HashSet::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, background_rx) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        std::fs::remove_dir_all(&linked_dir).expect("remove linked worktree");
        events::handle_event(
            &linked_dir.join("Cargo.toml"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        let past = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("1s subtraction should not underflow");
        pending_disk.insert(
            label,
            WatchState::Pending {
                debounce_deadline: past,
                max_deadline:      past,
            },
        );
        let disk_limit = Arc::new(tokio::sync::Semaphore::new(1));
        let (disk_done_tx, disk_done_rx) = mpsc::channel();
        refresh::fire_disk_updates(
            test_support::test_runtime().handle(),
            &disk_limit,
            &disk_done_tx,
            &background_tx,
            &projects,
            &mut pending_disk,
            &test_metadata_dispatch(
                &HttpClient::new_without_github_auth_for_test(
                    test_support::test_runtime().handle().clone(),
                )
                .expect("test HTTP client"),
            ),
        );
        wait_for_completion(&disk_done_rx);

        let mut got_zero = false;
        while let Ok(msg) = background_rx.try_recv() {
            if let BackgroundMsg::DiskUsageBatch { root_path, entries } = msg
                && root_path.as_path() == linked_dir
                && entries.len() == 1
                && entries.iter().any(|(path, sizes)| {
                    path.as_path() == linked_dir
                        && sizes.total == 0
                        && sizes.in_project_target == 0
                        && sizes.in_project_non_target == 0
                })
            {
                got_zero = true;
            }
        }
        assert!(
            got_zero,
            "expected zero-byte disk usage for removed worktree"
        );
    }

    #[test]
    fn removed_worktree_emits_zero_disk_usage() {
        assert_removed_worktree_emits_zero_disk_usage(RemovedWorktreeFixture::Package);
        assert_removed_worktree_emits_zero_disk_usage(RemovedWorktreeFixture::Workspace);
    }

    /// When notify delivers an event via a symlinked path, the candidate
    /// should be canonicalized so it matches the real path in `discovered`.
    // Uses `std::os::unix::fs::symlink`; Windows symlink creation needs a
    // distinct API and elevated privileges, so this case is unix-only.
    #[cfg(unix)]
    #[test]
    fn symlinked_event_path_canonicalizes_to_real_project() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real_dir = tmp.path().join("real_project");
        std::fs::create_dir_all(&real_dir).expect("create real dir");
        std::fs::write(real_dir.join("Cargo.toml"), "[package]\nname = \"real\"").expect("write");

        let link_parent = tmp.path().join("links");
        std::fs::create_dir_all(&link_parent).expect("create link parent");
        std::os::unix::fs::symlink(&real_dir, link_parent.join("linked_project"))
            .expect("create symlink");

        let watch_roots = vec![AbsolutePath::from(tmp.path())];
        let project_parents = HashSet::from([AbsolutePath::from(tmp.path())]);
        // Insert `real_dir`'s canonical path into `discovered` to mark the real project as known.
        let canonical = real_dir.canonicalize().expect("canonicalize");
        let discovered = HashSet::from([AbsolutePath::from(canonical)]);
        let projects = HashMap::new();
        let event_context = EventContext {
            watch_roots:     &watch_roots,
            projects:        &projects,
            project_parents: &project_parents,
            discovered:      &discovered,
        };
        let (background_tx, _) = channel::unbounded();
        let mut pending_disk = HashMap::new();
        let mut pending_git = HashMap::new();
        let mut pending_new = HashMap::new();

        // Call `events::handle_event` through `link_parent`'s symlink path.
        events::handle_event(
            &link_parent
                .join("linked_project")
                .join("src")
                .join("lib.rs"),
            &event_context,
            &background_tx,
            &mut pending_disk,
            &mut pending_git,
            &mut pending_new,
        );

        assert!(
            pending_new.is_empty(),
            "symlinked path should canonicalize and match discovered project, \
                 but got: {pending_new:?}"
        );
    }
}
