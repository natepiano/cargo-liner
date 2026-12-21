use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
#[cfg(test)]
use std::thread::JoinHandle;
use std::time::Instant;

#[cfg(test)]
use tokio::runtime::Handle;
use tui_pane::Theme;
use tui_pane::ThemeRegistry;
use tui_pane::ThemeState;

use super::app::GithubQuotaRefresh;
use super::app::QuotaFetchCompletion;
use super::app::QuotaFetchPermit;
use crate::channel;
use crate::channel::Receiver;
use crate::channel::SendError;
use crate::channel::Sender;
use crate::config;
use crate::config::CargoPortConfig;
use crate::config::NonRustInclusion;
use crate::http::HttpClient;
use crate::http::ServiceKind;
use crate::http::ServiceRecovery;
use crate::lint;
use crate::lint::RuntimeHandle;
use crate::lint::SpawnResult;
use crate::project::AbsolutePath;
use crate::project::WorkspaceMetadataStore;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::ExcludeDirs;
use crate::themes;
use crate::watcher;
use crate::watcher::WatcherMsg;
use crate::watcher::WatcherSpawn;

#[derive(Clone, Debug)]
enum StartupProfile {
    Production,
    #[cfg(test)]
    QuietUnitTest(StartupEffects),
}

impl StartupProfile {
    const fn production() -> Self { Self::Production }

    #[cfg(test)]
    const fn quiet_unit_test() -> Self { Self::QuietUnitTest(StartupEffects::quiet_unit_test()) }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StartupEffects {
    pub(super) watcher:                  StartupEffect,
    pub(super) lint_runtime:             StartupEffect,
    pub(super) lint_history_hydration:   StartupEffect,
    pub(super) lint_cache_scan:          StartupEffect,
    github_rate_limit_prime:             StartupEffect,
    service_retry_probes:                StartupEffect,
    pub(super) cpu_monitor:              StartupEffect,
    pub(super) theme_directory:          StartupEffect,
    pub(super) process_globals:          StartupEffect,
    host_github_auth:                    StartupEffect,
    pub(super) priority_detail_fetch:    StartupEffect,
    pub(super) startup_git_first_commit: StartupEffect,
    pub(super) startup_project_details:  StartupEffect,
    pub(super) streaming_scan:           StartupEffect,
}

#[cfg(test)]
impl StartupEffects {
    const fn quiet_unit_test() -> Self {
        Self {
            watcher:                  StartupEffect::Suppressed,
            lint_runtime:             StartupEffect::Suppressed,
            lint_history_hydration:   StartupEffect::Suppressed,
            lint_cache_scan:          StartupEffect::Suppressed,
            github_rate_limit_prime:  StartupEffect::Suppressed,
            service_retry_probes:     StartupEffect::Suppressed,
            cpu_monitor:              StartupEffect::Suppressed,
            theme_directory:          StartupEffect::Suppressed,
            process_globals:          StartupEffect::Suppressed,
            host_github_auth:         StartupEffect::Suppressed,
            priority_detail_fetch:    StartupEffect::Suppressed,
            startup_git_first_commit: StartupEffect::Suppressed,
            startup_project_details:  StartupEffect::Suppressed,
            streaming_scan:           StartupEffect::Suppressed,
        }
    }

    const fn quiet_unit_test_with_lint_runtime() -> Self {
        Self {
            lint_runtime: StartupEffect::Real,
            ..Self::quiet_unit_test()
        }
    }

    /// Unit fixture policy for startup code that needs fixture-owned paths.
    ///
    /// Enables only `theme_directory`, which reads the temp directory installed
    /// by `FixtureDirs`. `watcher`, `lint_runtime`, `lint_history_hydration`,
    /// `priority_detail_fetch`, `startup_git_first_commit`,
    /// `startup_project_details`, `streaming_scan`, and `process_globals` stay
    /// suppressed because `TestApp` does not own join handles for their worker
    /// threads, Rayon jobs, Tokio tasks, or process-global theme/config slots.
    pub(super) const fn local_startup_unit_test() -> Self {
        Self {
            theme_directory: StartupEffect::Real,
            host_github_auth: StartupEffect::Suppressed,
            ..Self::quiet_unit_test()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartupEffect {
    Real,
    Suppressed,
}

/// The service profile owns the source of storage and sccache replies.
#[cfg(test)]
pub(super) enum BackgroundQuerySource {
    System,
    QueuedReplies,
}

impl StartupEffect {
    const fn runs(self) -> bool { matches!(self, Self::Real) }
}

#[derive(Clone, Debug)]
pub struct StartupServices {
    profile:                StartupProfile,
    counts:                 Rc<RefCell<StartupEffectCounts>>,
    #[cfg(test)]
    lint_runtime_shutdowns: Rc<RefCell<Vec<JoinHandle<()>>>>,
    #[cfg(test)]
    fixture_cache_root:     Rc<RefCell<Option<PathBuf>>>,
}

impl StartupServices {
    #[cfg(test)]
    pub(super) const fn background_query_source(&self) -> BackgroundQuerySource {
        match self.profile {
            StartupProfile::Production => BackgroundQuerySource::System,
            StartupProfile::QuietUnitTest(_) => BackgroundQuerySource::QueuedReplies,
        }
    }

    fn new(profile: StartupProfile) -> Self {
        Self {
            profile,
            counts: Rc::new(RefCell::new(StartupEffectCounts::default())),
            #[cfg(test)]
            lint_runtime_shutdowns: Rc::new(RefCell::new(Vec::new())),
            #[cfg(test)]
            fixture_cache_root: Rc::new(RefCell::new(None)),
        }
    }

    #[cfg(test)]
    pub(super) fn quiet_unit_test() -> Self { Self::new(StartupProfile::quiet_unit_test()) }

    #[cfg(test)]
    pub(super) fn quiet_unit_test_with_lint_runtime() -> Self {
        Self::new(StartupProfile::QuietUnitTest(
            StartupEffects::quiet_unit_test_with_lint_runtime(),
        ))
    }

    #[cfg(test)]
    pub(super) fn local_startup_unit_test() -> Self {
        Self::new(StartupProfile::QuietUnitTest(
            StartupEffects::local_startup_unit_test(),
        ))
    }

    pub(super) fn install_active_config(&self, cargo_port_config: &CargoPortConfig) {
        if self.allows(StartupEffectKind::ProcessGlobals) {
            config::set_active_config(cargo_port_config);
            self.record_real(StartupEffectKind::ProcessGlobals);
        } else {
            self.record_suppressed(StartupEffectKind::ProcessGlobals);
        }
    }

    pub(super) fn themes_dir(&self) -> CargoPortConfigurationPathResolution {
        if self.allows(StartupEffectKind::ThemeDirectory) {
            self.record_real(StartupEffectKind::ThemeDirectory);
            themes::themes_dir()
        } else {
            self.record_suppressed(StartupEffectKind::ThemeDirectory);
            CargoPortConfigurationPathResolution::PlatformDirectoryUnavailable
        }
    }

    pub(super) fn install_theme_state(
        &self,
        registry: ThemeRegistry,
        initial_theme: Theme,
        focused_pane_tint: bool,
        transparent: bool,
    ) {
        if self.allows(StartupEffectKind::ProcessGlobals) {
            tui_pane::install_theme_state(ThemeState::with_registry(registry, initial_theme));
            tui_pane::set_focused_pane_tint(focused_pane_tint);
            tui_pane::set_transparent_background(transparent);
            self.record_real(StartupEffectKind::ProcessGlobals);
        } else {
            self.record_suppressed(StartupEffectKind::ProcessGlobals);
        }
    }

    pub(super) fn replace_theme_registry(&self, registry: ThemeRegistry) {
        if self.allows(StartupEffectKind::ProcessGlobals) {
            tui_pane::replace_registry(registry);
            self.record_real(StartupEffectKind::ProcessGlobals);
        } else {
            self.record_suppressed(StartupEffectKind::ProcessGlobals);
        }
    }

    pub(super) fn publish_active_theme(
        &self,
        theme: Arc<Theme>,
        focused_pane_tint: bool,
        transparent: bool,
    ) {
        if self.allows(StartupEffectKind::ProcessGlobals) {
            tui_pane::set_active_theme(theme);
            tui_pane::set_focused_pane_tint(focused_pane_tint);
            tui_pane::set_transparent_background(transparent);
            self.record_real(StartupEffectKind::ProcessGlobals);
        } else {
            self.record_suppressed(StartupEffectKind::ProcessGlobals);
        }
    }

    pub(super) fn spawn_lint_runtime(
        &self,
        cargo_port_config: &CargoPortConfig,
        background_tx: Sender<BackgroundMsg>,
    ) -> LintRuntimeStartup {
        if !self.allows(StartupEffectKind::LintRuntime) {
            self.record_suppressed(StartupEffectKind::LintRuntime);
            return LintRuntimeStartup::default();
        }
        #[cfg(test)]
        let fixture_config = self.fixture_cache_root.borrow().clone().map(|cache_root| {
            let mut cargo_port_config = cargo_port_config.clone();
            cargo_port_config.cache.root = cache_root.display().to_string();
            cargo_port_config
        });
        #[cfg(test)]
        let cargo_port_config = fixture_config.as_ref().unwrap_or(cargo_port_config);
        let spawn = match &self.profile {
            StartupProfile::Production => lint::spawn(cargo_port_config, background_tx),
            #[cfg(test)]
            StartupProfile::QuietUnitTest(_) => {
                RuntimeHandle::spawn_for_test(cargo_port_config, background_tx)
            },
        };
        let SpawnResult::Running {
            handle,
            #[cfg(test)]
            supervisor,
        } = spawn
        else {
            return LintRuntimeStartup::default();
        };
        self.record_real(StartupEffectKind::LintRuntime);
        #[cfg(test)]
        self.lint_runtime_shutdowns.borrow_mut().push(supervisor);
        LintRuntimeStartup {
            handle:  Some(handle),
            warning: None,
        }
    }

    pub(super) fn spawn_watcher(&self, startup: WatcherStartup<'_>) -> WatcherHandle {
        if self.allows(StartupEffectKind::Watcher) {
            self.record_real(StartupEffectKind::Watcher);
            WatcherHandle::active(watcher::spawn_watcher(WatcherSpawn {
                watch_roots:         startup.watch_roots,
                background_tx:       startup.background_tx,
                source_measurements: startup.source_measurements,
                non_rust:            startup.non_rust,
                exclude_dirs:        startup.exclude_dirs,
                client:              startup.client,
                lint_runtime:        startup.lint_runtime,
                metadata_store:      startup.metadata_store,
            }))
        } else {
            self.record_suppressed(StartupEffectKind::Watcher);
            WatcherHandle::disabled()
        }
    }

    pub(super) fn spawn_streaming_scan(
        &self,
        startup: StreamingScanStartup<'_>,
    ) -> StreamingScanStart {
        let effect = self.streaming_scan_effect();
        self.record_streaming_scan(effect);
        if effect == StartupEffect::Suppressed {
            let (sender, receiver) = channel::unbounded();
            return StreamingScanStart {
                sender,
                receiver,
                effect,
            };
        }

        let (sender, receiver) = scan::spawn_streaming_scan(
            startup.scan_dirs,
            startup.inline_dirs,
            startup.non_rust,
            startup.exclude_dirs,
            startup.client,
            startup.metadata_store,
            startup.source_measurements,
        );
        StreamingScanStart {
            sender,
            receiver,
            effect,
        }
    }

    pub(super) fn spawn_github_rate_limit_prime(
        &self,
        client: HttpClient,
        permit: QuotaFetchPermit,
    ) {
        if !self.allows(StartupEffectKind::GithubRateLimitPrime) {
            self.record_suppressed(StartupEffectKind::GithubRateLimitPrime);
            permit.complete(QuotaFetchCompletion::Failed);
            return;
        }
        self.record_real(StartupEffectKind::GithubRateLimitPrime);
        thread::spawn(move || {
            permit.fetch(&client);
        });
    }

    pub(super) fn spawn_service_retry_probe(
        &self,
        sender: Sender<BackgroundMsg>,
        client: HttpClient,
        service: ServiceKind,
        quota_refresh: GithubQuotaRefresh,
    ) {
        if !self.allows(StartupEffectKind::ServiceRetryProbes) {
            self.record_suppressed(StartupEffectKind::ServiceRetryProbes);
            return;
        }
        self.record_real(StartupEffectKind::ServiceRetryProbes);
        let http_config = config::active_config().http;
        thread::spawn(move || {
            thread::sleep(http_config.unavailable_grace());
            if matches!(
                probe_service_with_quota(&client, service, &quota_refresh),
                ServiceRecovery::Recovered
            ) {
                scan::emit_service_recovered(&sender, service);
                return;
            }
            let _ = sender.send(BackgroundMsg::ServiceUnreachableConfirmed { service });
            loop {
                if matches!(
                    probe_service_with_quota(&client, service, &quota_refresh),
                    ServiceRecovery::Recovered
                ) {
                    scan::emit_service_recovered(&sender, service);
                    break;
                }
                thread::sleep(http_config.retry());
            }
        });
    }

    pub(super) const fn lint_history_hydration_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::LintHistoryHydration)
    }

    pub(super) const fn lint_cache_scan_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::LintCacheScan)
    }

    pub(super) const fn cpu_monitor_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::CpuMonitor)
    }

    pub(super) const fn process_globals_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::ProcessGlobals)
    }

    pub(super) const fn theme_directory_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::ThemeDirectory)
    }

    pub(super) const fn priority_detail_fetch_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::PriorityDetailFetch)
    }

    pub(super) const fn startup_git_first_commit_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::GitFirstCommit)
    }

    pub(super) const fn startup_project_details_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::ProjectDetails)
    }

    pub(super) const fn streaming_scan_effect(&self) -> StartupEffect {
        self.effect(StartupEffectKind::StreamingScan)
    }

    pub(super) fn record_lint_history_hydration(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::LintHistoryHydration, effect);
    }

    pub(super) fn record_lint_cache_scan(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::LintCacheScan, effect);
    }

    pub(super) fn record_cpu_monitor(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::CpuMonitor, effect);
    }

    pub(super) fn record_process_globals(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::ProcessGlobals, effect);
    }

    pub(super) fn record_theme_directory(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::ThemeDirectory, effect);
    }

    pub(super) fn record_priority_detail_fetch(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::PriorityDetailFetch, effect);
    }

    pub(super) fn record_startup_git_first_commit(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::GitFirstCommit, effect);
    }

    pub(super) fn record_startup_project_details(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::ProjectDetails, effect);
    }

    fn record_streaming_scan(&self, effect: StartupEffect) {
        self.record_effect(StartupEffectKind::StreamingScan, effect);
    }

    #[cfg(test)]
    pub(super) fn test_http_client(&self, handle: Handle) -> Option<HttpClient> {
        if self.allows(StartupEffectKind::HostGithubAuth) {
            self.record_real(StartupEffectKind::HostGithubAuth);
            HttpClient::new(handle)
        } else {
            self.record_suppressed(StartupEffectKind::HostGithubAuth);
            HttpClient::new_without_github_auth_for_test(handle)
        }
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> StartupEffectCounts { *self.counts.borrow() }

    #[cfg(test)]
    pub(super) fn lint_runtime_shutdown_count_for_test(&self) -> usize {
        self.lint_runtime_shutdowns.borrow().len()
    }

    #[cfg(test)]
    pub(super) fn join_lint_runtime_shutdowns_for_test(&self) {
        let supervisors: Vec<_> = self.lint_runtime_shutdowns.borrow_mut().drain(..).collect();
        for supervisor in supervisors {
            assert!(
                supervisor.join().is_ok(),
                "lint runtime supervisor should exit cleanly"
            );
        }
    }

    #[cfg(test)]
    pub(super) fn set_fixture_cache_root_for_test(&self, cache_root: PathBuf) {
        *self.fixture_cache_root.borrow_mut() = Some(cache_root);
    }

    #[cfg(test)]
    pub(super) const fn has_production_profile_for_test(&self) -> bool {
        matches!(self.profile, StartupProfile::Production)
    }

    #[cfg(test)]
    pub(super) const fn requires_fixture_cache_root_for_test(&self) -> bool {
        self.effect(StartupEffectKind::LintRuntime).runs()
            || self.effect(StartupEffectKind::LintHistoryHydration).runs()
            || self.effect(StartupEffectKind::LintCacheScan).runs()
    }

    #[cfg(test)]
    pub(super) const fn serializes_process_globals_for_test(&self) -> bool {
        self.effect(StartupEffectKind::ProcessGlobals).runs()
    }

    const fn allows(&self, kind: StartupEffectKind) -> bool { self.effect(kind).runs() }

    const fn effect(&self, kind: StartupEffectKind) -> StartupEffect {
        match &self.profile {
            StartupProfile::Production => match kind {
                StartupEffectKind::Watcher
                | StartupEffectKind::LintRuntime
                | StartupEffectKind::LintHistoryHydration
                | StartupEffectKind::LintCacheScan
                | StartupEffectKind::GithubRateLimitPrime
                | StartupEffectKind::ServiceRetryProbes
                | StartupEffectKind::CpuMonitor
                | StartupEffectKind::ThemeDirectory
                | StartupEffectKind::ProcessGlobals
                | StartupEffectKind::PriorityDetailFetch
                | StartupEffectKind::GitFirstCommit
                | StartupEffectKind::ProjectDetails
                | StartupEffectKind::StreamingScan => StartupEffect::Real,
                #[cfg(test)]
                StartupEffectKind::HostGithubAuth => StartupEffect::Real,
            },
            #[cfg(test)]
            StartupProfile::QuietUnitTest(effects) => match kind {
                StartupEffectKind::Watcher => effects.watcher,
                StartupEffectKind::LintRuntime => effects.lint_runtime,
                StartupEffectKind::LintHistoryHydration => effects.lint_history_hydration,
                StartupEffectKind::LintCacheScan => effects.lint_cache_scan,
                StartupEffectKind::GithubRateLimitPrime => effects.github_rate_limit_prime,
                StartupEffectKind::ServiceRetryProbes => effects.service_retry_probes,
                StartupEffectKind::CpuMonitor => effects.cpu_monitor,
                StartupEffectKind::ThemeDirectory => effects.theme_directory,
                StartupEffectKind::ProcessGlobals => effects.process_globals,
                #[cfg(test)]
                StartupEffectKind::HostGithubAuth => effects.host_github_auth,
                StartupEffectKind::PriorityDetailFetch => effects.priority_detail_fetch,
                StartupEffectKind::GitFirstCommit => effects.startup_git_first_commit,
                StartupEffectKind::ProjectDetails => effects.startup_project_details,
                StartupEffectKind::StreamingScan => effects.streaming_scan,
            },
        }
    }

    fn record_effect(&self, kind: StartupEffectKind, effect: StartupEffect) {
        if effect.runs() {
            self.record_real(kind);
        } else {
            self.record_suppressed(kind);
        }
    }

    fn record_real(&self, kind: StartupEffectKind) {
        self.counts.borrow_mut().count_for(kind).real += 1;
    }

    fn record_suppressed(&self, kind: StartupEffectKind) {
        self.counts.borrow_mut().count_for(kind).suppressed += 1;
    }
}

#[derive(Clone)]
pub(super) enum WatcherHandle {
    Active(Sender<WatcherMsg>),
    Disabled,
}

impl WatcherHandle {
    pub(super) const fn disabled() -> Self { Self::Disabled }

    pub(super) const fn active(sender: Sender<WatcherMsg>) -> Self { Self::Active(sender) }

    pub(super) fn send(&self, msg: WatcherMsg) -> Result<(), SendError<WatcherMsg>> {
        match self {
            Self::Active(sender) => sender.send(msg),
            Self::Disabled => Ok(()),
        }
    }
}

#[derive(Clone)]
pub(super) struct StartupEnvironment {
    pub(super) source_measurements: Arc<SourceMeasurements>,
    pub(super) http_client:         HttpClient,
    pub(super) scan_started_at:     Instant,
    pub(super) metadata_store:      Arc<Mutex<WorkspaceMetadataStore>>,
    pub(super) startup_services:    StartupServices,
}

impl StartupEnvironment {
    pub(super) fn production(
        http_client: HttpClient,
        scan_started_at: Instant,
        metadata_store: Arc<Mutex<WorkspaceMetadataStore>>,
        source_measurements: Arc<SourceMeasurements>,
    ) -> Self {
        Self {
            http_client,
            scan_started_at,
            metadata_store,
            startup_services: StartupServices::new(StartupProfile::production()),
            source_measurements,
        }
    }

    #[cfg(test)]
    pub(super) fn with_services(
        http_client: HttpClient,
        scan_started_at: Instant,
        metadata_store: Arc<Mutex<WorkspaceMetadataStore>>,
        startup_services: StartupServices,
    ) -> Self {
        Self {
            http_client,
            scan_started_at,
            metadata_store,
            startup_services,
            source_measurements: Arc::default(),
        }
    }
}

pub(super) struct WatcherStartup<'a> {
    pub(super) watch_roots:         &'a [AbsolutePath],
    pub(super) background_tx:       Sender<BackgroundMsg>,
    pub(super) source_measurements: Arc<SourceMeasurements>,
    pub(super) non_rust:            NonRustInclusion,
    pub(super) exclude_dirs:        ExcludeDirs,
    pub(super) client:              HttpClient,
    pub(super) lint_runtime:        Option<RuntimeHandle>,
    pub(super) metadata_store:      Arc<Mutex<WorkspaceMetadataStore>>,
}

pub(super) struct StreamingScanStartup<'a> {
    pub(super) source_measurements: Arc<SourceMeasurements>,
    pub(super) scan_dirs:           Vec<AbsolutePath>,
    pub(super) inline_dirs:         &'a [String],
    pub(super) exclude_dirs:        ExcludeDirs,
    pub(super) non_rust:            NonRustInclusion,
    pub(super) client:              HttpClient,
    pub(super) metadata_store:      Arc<Mutex<WorkspaceMetadataStore>>,
}

pub(super) struct StreamingScanStart {
    pub(super) sender:   Sender<BackgroundMsg>,
    pub(super) receiver: Receiver<BackgroundMsg>,
    pub(super) effect:   StartupEffect,
}

#[derive(Clone, Default)]
pub(super) struct LintRuntimeStartup {
    pub(super) handle:  Option<RuntimeHandle>,
    pub(super) warning: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StartupEffectCounts {
    watcher:                  EffectCount,
    lint_runtime:             EffectCount,
    lint_history_hydration:   EffectCount,
    lint_cache_scan:          EffectCount,
    github_rate_limit_prime:  EffectCount,
    service_retry_probes:     EffectCount,
    cpu_monitor:              EffectCount,
    theme_directory:          EffectCount,
    process_globals:          EffectCount,
    host_github_auth:         EffectCount,
    priority_detail_fetch:    EffectCount,
    startup_git_first_commit: EffectCount,
    startup_project_details:  EffectCount,
    streaming_scan:           EffectCount,
}

impl StartupEffectCounts {
    #[cfg(test)]
    pub(super) const fn real_total(self) -> usize {
        self.watcher.real
            + self.lint_runtime.real
            + self.lint_history_hydration.real
            + self.lint_cache_scan.real
            + self.github_rate_limit_prime.real
            + self.service_retry_probes.real
            + self.cpu_monitor.real
            + self.theme_directory.real
            + self.process_globals.real
            + self.host_github_auth.real
            + self.priority_detail_fetch.real
            + self.startup_git_first_commit.real
            + self.startup_project_details.real
            + self.streaming_scan.real
    }

    #[cfg(test)]
    pub(super) const fn watcher(self) -> EffectCount { self.watcher }

    #[cfg(test)]
    pub(super) const fn lint_runtime(self) -> EffectCount { self.lint_runtime }

    #[cfg(test)]
    pub(super) const fn lint_history_hydration(self) -> EffectCount { self.lint_history_hydration }

    #[cfg(test)]
    pub(super) const fn lint_cache_scan(self) -> EffectCount { self.lint_cache_scan }

    #[cfg(test)]
    pub(super) const fn github_rate_limit_prime(self) -> EffectCount {
        self.github_rate_limit_prime
    }

    #[cfg(test)]
    pub(super) const fn service_retry_probes(self) -> EffectCount { self.service_retry_probes }

    #[cfg(test)]
    pub(super) const fn cpu_monitor(self) -> EffectCount { self.cpu_monitor }

    #[cfg(test)]
    pub(super) const fn theme_directory(self) -> EffectCount { self.theme_directory }

    #[cfg(test)]
    pub(super) const fn process_globals(self) -> EffectCount { self.process_globals }

    #[cfg(test)]
    pub(super) const fn host_github_auth(self) -> EffectCount { self.host_github_auth }

    #[cfg(test)]
    pub(super) const fn startup_project_details(self) -> EffectCount {
        self.startup_project_details
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EffectCount {
    real:       usize,
    suppressed: usize,
}

impl EffectCount {
    #[cfg(test)]
    pub(super) const fn real(self) -> usize { self.real }

    #[cfg(test)]
    pub(super) const fn suppressed(self) -> usize { self.suppressed }
}

impl StartupEffectCounts {
    const fn count_for(&mut self, kind: StartupEffectKind) -> &mut EffectCount {
        match kind {
            StartupEffectKind::Watcher => &mut self.watcher,
            StartupEffectKind::LintRuntime => &mut self.lint_runtime,
            StartupEffectKind::LintHistoryHydration => &mut self.lint_history_hydration,
            StartupEffectKind::LintCacheScan => &mut self.lint_cache_scan,
            StartupEffectKind::GithubRateLimitPrime => &mut self.github_rate_limit_prime,
            StartupEffectKind::ServiceRetryProbes => &mut self.service_retry_probes,
            StartupEffectKind::CpuMonitor => &mut self.cpu_monitor,
            StartupEffectKind::ThemeDirectory => &mut self.theme_directory,
            StartupEffectKind::ProcessGlobals => &mut self.process_globals,
            #[cfg(test)]
            StartupEffectKind::HostGithubAuth => &mut self.host_github_auth,
            StartupEffectKind::PriorityDetailFetch => &mut self.priority_detail_fetch,
            StartupEffectKind::GitFirstCommit => &mut self.startup_git_first_commit,
            StartupEffectKind::ProjectDetails => &mut self.startup_project_details,
            StartupEffectKind::StreamingScan => &mut self.streaming_scan,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupEffectKind {
    Watcher,
    LintRuntime,
    LintHistoryHydration,
    LintCacheScan,
    GithubRateLimitPrime,
    ServiceRetryProbes,
    CpuMonitor,
    ThemeDirectory,
    ProcessGlobals,
    #[cfg(test)]
    HostGithubAuth,
    PriorityDetailFetch,
    GitFirstCommit,
    ProjectDetails,
    StreamingScan,
}
#[cfg(test)]
use std::path::PathBuf;

use crate::config::CargoPortConfigurationPathResolution;
use crate::scan::SourceMeasurements;

fn probe_service_with_quota(
    client: &HttpClient,
    service: ServiceKind,
    quota_refresh: &GithubQuotaRefresh,
) -> ServiceRecovery {
    match service {
        ServiceKind::GitHub => quota_refresh.probe_recovery(client),
        ServiceKind::CratesIo => client.probe_service(service),
    }
}
