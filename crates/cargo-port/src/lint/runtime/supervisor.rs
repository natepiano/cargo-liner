use std::time::Duration;
#[cfg(test)]
use std::time::SystemTime;

use tui_pane::PERF_LOG_TARGET;
use tui_pane::parse_rfc3339_timestamp;

use super::AbsolutePath;
use super::Arc;
use super::AtomicBool;
use super::BackgroundMsg;
use super::CachedLintStatus;
use super::CargoPortConfig;
use super::ChildSlot;
use super::DEFER_RETRY;
use super::DELETE_LINT_DEBOUNCE;
use super::DateTime;
use super::DiscoveryLint;
use super::FixedOffset;
use super::HashMap;
use super::HashSet;
use super::Instant;
use super::JoinHandle;
use super::LINT_DEBOUNCE;
use super::LatestLintRecord;
use super::LintChildOwnership;
use super::LintCommandConfig;
use super::LintConfig;
use super::LintEventKind;
use super::LintPause;
use super::LintRunStatus;
use super::LintStatus;
use super::LintTriggerEvent;
use super::LintTriggerKind;
use super::Local;
use super::Mutex;
use super::Ordering;
use super::Path;
use super::PauseState;
use super::ProjectPause;
use super::RecvTimeoutError;
use super::RegisterProjectRequest;
use super::RunAttempt;
use super::RunCommandsConfig;
use super::STOP_POLL;
use super::Sender;
use super::StdReceiver;
use super::StdSender;
use super::handle::StartupLintRequestTime;
use super::latest_lint_record;
use super::mpsc;
use super::paths;
use super::project_availability;
use super::project_availability::ProjectAvailability;
use super::publish_status;
use super::request;
use super::request::WatchEligibility;
use super::run_commands_for_project;
use super::run_origin;
use super::run_origin::LintRunOrigin;
use super::status;
use super::thread;
use crate::config;
use crate::config::CacheRetentionPolicy;
use crate::lint;
use crate::lint::CacheRetentionLimit;
#[cfg(test)]
use crate::lint::LintRunDuration;
#[cfg(test)]
use crate::lint::LintRunFinishTime;
use crate::lint::PersistedLintPause;
#[cfg(test)]
use crate::lint::constants::RUNTIME_TEST_DEBOUNCE;
#[cfg(test)]
use crate::lint::constants::RUNTIME_TEST_DEFER_RETRY;
#[cfg(test)]
use crate::lint::constants::RUNTIME_TEST_DELETE_DEBOUNCE;
#[cfg(test)]
use crate::lint::constants::RUNTIME_TEST_IDLE;
#[cfg(test)]
use crate::lint::constants::RUNTIME_TEST_STOP_POLL;
use crate::lint::latest_status;
use crate::lint::run_lock;
use crate::lint::run_lock::HeldRunLock;
use crate::lint::run_lock::RunLockAttempt;

/// Debounce, quiet-time and poll intervals for lint workers. [`spawn`] builds
/// it from `LintConfig`; tests spawn with shorter intervals so a trigger lints
/// in milliseconds.
#[derive(Clone, Copy)]
pub(super) struct LintTiming {
    /// Wait after a create or modify trigger before its run starts.
    debounce:        Duration,
    /// Wait after a removal trigger before its run starts.
    delete_debounce: Duration,
    /// Quiet time a watcher trigger waits out before its run starts, from
    /// `LintConfig::idle_before_lint_secs`. Zero leaves only the debounces.
    idle:            Duration,
    /// Shortest wait before retrying a run a lint command deferred,
    /// `DEFER_RETRY` in production.
    defer_retry:     Duration,
    /// Longest a worker blocks before rechecking its `stop` flag, and its wait
    /// between attempts to take a run lock another instance holds.
    stop_poll:       Duration,
}

impl LintTiming {
    #[cfg(test)]
    pub(super) const fn for_test() -> Self {
        Self {
            debounce:        RUNTIME_TEST_DEBOUNCE,
            delete_debounce: RUNTIME_TEST_DELETE_DEBOUNCE,
            idle:            RUNTIME_TEST_IDLE,
            defer_retry:     RUNTIME_TEST_DEFER_RETRY,
            stop_poll:       RUNTIME_TEST_STOP_POLL,
        }
    }

    /// The wait before a run for `event`. A watcher trigger waits for the
    /// longer of its debounce and the idle time; a `Startup` trigger keeps its
    /// debounce, so a startup catch-up lint is not held back.
    fn debounce_for(self, event: &LintTriggerEvent) -> Duration {
        let debounce = match event.event_kind {
            LintEventKind::Remove => self.delete_debounce,
            LintEventKind::CreateOrModify => self.debounce,
        };
        match event.trigger {
            LintTriggerKind::Startup => debounce,
            LintTriggerKind::Manifest | LintTriggerKind::Lockfile | LintTriggerKind::RustSource => {
                debounce.max(self.idle)
            },
        }
    }
}

impl From<&LintConfig> for LintTiming {
    fn from(lint: &LintConfig) -> Self {
        Self {
            debounce:        LINT_DEBOUNCE,
            delete_debounce: DELETE_LINT_DEBOUNCE,
            idle:            Duration::from_secs(lint.idle_before_lint_secs),
            defer_retry:     DEFER_RETRY,
            stop_poll:       STOP_POLL,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ScheduledLintRun {
    pub(super) deadline:     Instant,
    pub(super) origin:       LintRunOrigin,
    /// Change time of the newest coalesced trigger. A run that started at or
    /// after it saw every change this run was scheduled for.
    pub(super) requested_at: DateTime<FixedOffset>,
}

impl ScheduledLintRun {
    fn coalesce(self, next: Self) -> Self {
        Self {
            deadline:     self.deadline.max(next.deadline),
            origin:       self.origin.merged_with(next.origin),
            requested_at: self.requested_at.max(next.requested_at),
        }
    }

    /// The retry of this run after a lint command deferred it at `now`. It
    /// waits for the longer of the idle time and `defer_retry`, so a busy agent
    /// with idle 0 is not called every debounce. It keeps `requested_at`, so a
    /// run another instance starts during the wait still covers it.
    fn retry_after_deferral(self, timing: LintTiming, now: Instant) -> Self {
        Self {
            deadline: now + timing.idle.max(timing.defer_retry),
            ..self
        }
    }
}

/// Whether a lint run is pending.
#[derive(Clone, Copy)]
pub(super) enum LintRunSchedule {
    Unscheduled,
    Pending(ScheduledLintRun),
}

/// Whether a freshly spawned worker runs a lint immediately or waits idle for
/// a trigger. Startup sync always spawns workers `Idle` — the app drives any
/// startup lints after the startup phase completes (see
/// `App::kick_off_startup_lints`), so the supervisor never adds lint work to
/// the startup window. Only live post-startup discovery (`for_discovery`) runs
/// immediately, and only when discovery linting is enabled.
#[derive(Clone, Copy)]
pub(super) enum WorkerStart {
    Idle,
    RunNow,
}

impl WorkerStart {
    const fn for_discovery(discovery_lint: DiscoveryLint) -> Self {
        match discovery_lint {
            DiscoveryLint::Immediate => Self::RunNow,
            DiscoveryLint::Deferred => Self::Idle,
        }
    }

    fn initial_scheduled_run(self) -> LintRunSchedule {
        match self {
            Self::Idle => LintRunSchedule::Unscheduled,
            Self::RunNow => LintRunSchedule::Pending(ScheduledLintRun {
                deadline:     Instant::now(),
                origin:       LintRunOrigin::Normal,
                requested_at: Local::now().fixed_offset(),
            }),
        }
    }
}

/// A trigger stamped with the wall-clock time of the change it asks to lint.
/// Any run — this instance's or another cargo-port instance's — that started
/// at or after `requested_at` has already linted that change.
pub(super) struct DispatchedTrigger {
    pub(super) event:        LintTriggerEvent,
    pub(super) requested_at: DateTime<FixedOffset>,
}

impl DispatchedTrigger {
    /// Stamp a trigger when it is sent. A watcher event is sent after the
    /// change it reports, so the send time never predates the change. The
    /// stamp is taken before the worker dequeues the trigger: a worker busy
    /// with a run leaves triggers queued behind it.
    pub(super) fn now(lint_trigger_event: LintTriggerEvent) -> Self {
        Self {
            event:        lint_trigger_event,
            requested_at: Local::now().fixed_offset(),
        }
    }

    /// Stamp a trigger with a known change time, such as a source mtime, or
    /// with the send time when the change time is unknown.
    pub(super) fn changed_at(
        event: LintTriggerEvent,
        request_time: StartupLintRequestTime,
    ) -> Self {
        match request_time {
            StartupLintRequestTime::AtRequest => Self::now(event),
            StartupLintRequestTime::SourceChangedAt(time) => Self {
                event,
                requested_at: DateTime::<Local>::from(time).fixed_offset(),
            },
        }
    }
}

pub(super) struct ProjectWorker {
    pub(super) stop:       Arc<AtomicBool>,
    pub(super) trigger_tx: StdSender<DispatchedTrigger>,
    pub(super) child:      ChildSlot,
    pub(super) handle:     JoinHandle<()>,
}

/// Shared configuration for spawning lint workers.
pub(super) struct WorkerConfig {
    pub(super) cache_root:      AbsolutePath,
    pub(super) commands:        Vec<LintCommandConfig>,
    pub(super) cache_retention: CacheRetentionLimit,
    pub(super) status_cache:    Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    /// Every worker reads this before starting a run and bails mid-run when a
    /// global or project pause kills its child.
    pub(super) pause_state:     Arc<PauseState>,
    /// Projects whose runs were killed or whose triggers arrived while paused.
    /// Drained on resume to re-dispatch the catch-up runs.
    pub(super) catch_up:        Arc<Mutex<HashSet<AbsolutePath>>>,
    pub(super) timing:          LintTiming,
}

/// Whether a completed run from another instance covers the request.
enum ForeignLintCoverage {
    DoesNotCoverRequest,
    CoversRequest(LintStatus),
}

/// Whether `RunClaim::Run` holds the project lock during lint.
enum LintRunExclusion {
    /// `HeldRunLock` holds the project lock for the entire run.
    Held { _lock: HeldRunLock },
    /// `try_acquire` could not open or lock the file.
    /// Run lint even if another instance repeats the work.
    Unprotected,
}

/// What [`WorkerContext::claim_run`] decided for one scheduled run.
enum RunClaim {
    /// Run the commands under this exclusion, kept for the whole run.
    Run(LintRunExclusion),
    /// Another instance's run covered the request; its result was published.
    Covered,
    /// The worker was stopped or paused while it waited for the lock.
    Cancelled,
}

enum RunClaimPhase {
    Uncontended,
    WaitingForForeignRun,
}

struct WorkerContext {
    project_root:    AbsolutePath,
    project_label:   String,
    cache_root:      AbsolutePath,
    commands:        Vec<LintCommandConfig>,
    cache_retention: CacheRetentionLimit,
    status_cache:    Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    child_slot:      ChildSlot,
    background_tx:   Sender<BackgroundMsg>,
    pause_state:     Arc<PauseState>,
    catch_up:        Arc<Mutex<HashSet<AbsolutePath>>>,
    stop:            Arc<AtomicBool>,
    trigger_rx:      StdReceiver<DispatchedTrigger>,
    start:           WorkerStart,
    timing:          LintTiming,
}

impl WorkerContext {
    fn run(self) {
        let mut scheduled_run = self.start.initial_scheduled_run();
        #[cfg(test)]
        {
            let start = match scheduled_run {
                LintRunSchedule::Pending(_) => WorkerStart::RunNow,
                LintRunSchedule::Unscheduled => WorkerStart::Idle,
            };
            if let Ok(mut starts) = self.pause_state.worker_starts.lock() {
                starts.insert(self.project_root.clone(), start);
                self.pause_state.worker_started.notify_all();
            }
        }
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }

            let timeout = match scheduled_run {
                LintRunSchedule::Unscheduled => self.timing.stop_poll,
                LintRunSchedule::Pending(scheduled) => scheduled
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .min(self.timing.stop_poll),
            };

            if let Ok(trigger) = self.trigger_rx.try_recv() {
                self.log_trigger(&trigger.event);
                scheduled_run = LintRunSchedule::Pending(schedule_lint_run(
                    scheduled_run,
                    &trigger,
                    self.timing,
                    Instant::now(),
                ));
            }

            match self.trigger_rx.recv_timeout(timeout) {
                Ok(trigger) => {
                    self.log_trigger(&trigger.event);
                    scheduled_run = LintRunSchedule::Pending(schedule_lint_run(
                        scheduled_run,
                        &trigger,
                        self.timing,
                        Instant::now(),
                    ));
                },
                Err(RecvTimeoutError::Timeout) => {},
                Err(RecvTimeoutError::Disconnected) => return,
            }

            if let LintRunSchedule::Pending(scheduled) = scheduled_run
                && Instant::now() >= scheduled.deadline
            {
                // `run_due` returns a retry `ScheduledLintRun` on deferral;
                // `schedule_lint_run` coalesces later triggers into
                // `scheduled_run` during that retry wait.
                scheduled_run = self.run_due(scheduled);
            }
        }
    }

    fn log_trigger(&self, trigger: &LintTriggerEvent) {
        tracing::debug!(
            path = %self.project_root.display(),
            trigger = ?trigger.trigger,
            event_kind = ?trigger.event_kind,
            removal = matches!(trigger.event_kind, LintEventKind::Remove),
            "lint_worker_trigger_received"
        );
    }

    /// Hold a run back while paused; remember the project so resume re-lints
    /// it under the same catch-up policy as the startup staleness sweep.
    /// Publish `Stale` so a trigger that arrives while paused shows the same
    /// cancelled marker as a run the pause killed mid-flight, rather than
    /// keeping its prior terminal dot.
    fn hold_for_pause(&self, origin: LintRunOrigin) {
        remember_catch_up(&self.catch_up, &self.project_root);
        publish_status(
            &self.status_cache,
            &self.project_root,
            LintStatus::Stale,
            &self.background_tx,
            origin,
        );
    }

    /// Take the project's run lock, waiting out a run another cargo-port
    /// instance holds it for. Returns `RunClaim::Covered` when the other
    /// instance's run started after this request and so already linted the
    /// change — that run's result is published in place of a second run —
    /// and `RunClaim::Cancelled` when this worker was stopped or paused while
    /// waiting.
    fn claim_run(&self, scheduled: ScheduledLintRun) -> RunClaim {
        let mut phase = RunClaimPhase::Uncontended;
        loop {
            match run_lock::try_acquire(&self.cache_root, &self.project_root) {
                Ok(RunLockAttempt::Acquired(lock)) => {
                    if matches!(phase, RunClaimPhase::WaitingForForeignRun)
                        && let ForeignLintCoverage::CoversRequest(status) = covering_status(
                            &self.cache_root,
                            &self.project_root,
                            scheduled.requested_at,
                        )
                    {
                        publish_status(
                            &self.status_cache,
                            &self.project_root,
                            status,
                            &self.background_tx,
                            scheduled.origin,
                        );
                        return RunClaim::Covered;
                    }
                    return RunClaim::Run(LintRunExclusion::Held { _lock: lock });
                },
                Ok(RunLockAttempt::Busy) => {
                    if matches!(phase, RunClaimPhase::Uncontended) {
                        phase = RunClaimPhase::WaitingForForeignRun;
                        self.publish_foreign_run(scheduled.origin);
                    }
                },
                Err(err) => {
                    tracing::warn!(
                        path = %self.project_root.display(),
                        error = %err,
                        "lint_run_lock_unavailable"
                    );
                    return RunClaim::Run(LintRunExclusion::Unprotected);
                },
            }
            thread::sleep(self.timing.stop_poll);
            if self.stop.load(Ordering::Relaxed) {
                return RunClaim::Cancelled;
            }
            if self.pause_state.project_pause(&self.project_root) == ProjectPause::Paused {
                self.hold_for_pause(scheduled.origin);
                return RunClaim::Cancelled;
            }
        }
    }

    /// Show another instance's in-flight run on this instance's spinner while
    /// waiting for it. Nothing is published unless `latest.json` reads as
    /// `Running`.
    fn publish_foreign_run(&self, origin: LintRunOrigin) {
        let status = latest_status::read_status_under(&self.cache_root, &self.project_root);
        if matches!(status, LintStatus::Running(..)) {
            publish_status(
                &self.status_cache,
                &self.project_root,
                status,
                &self.background_tx,
                origin,
            );
        }
    }

    /// Run `scheduled` now. Returns the retry when a lint command deferred
    /// the run; the run lock is released on return, so another instance can
    /// lint the project during the wait.
    fn run_due(&self, scheduled: ScheduledLintRun) -> LintRunSchedule {
        let origin = scheduled.origin;
        if self.pause_state.project_pause(&self.project_root) == ProjectPause::Paused {
            self.hold_for_pause(origin);
            return LintRunSchedule::Unscheduled;
        }
        if self.stop.load(Ordering::Relaxed)
            || project_availability::project_availability(&self.project_root)
                == ProjectAvailability::Unavailable
        {
            return LintRunSchedule::Unscheduled;
        }
        let RunClaim::Run(_run_exclusion) = self.claim_run(scheduled) else {
            return LintRunSchedule::Unscheduled;
        };
        tracing::trace!(
            target: PERF_LOG_TARGET,
            path = %self.project_root.display(),
            origin = ?origin,
            "lint_worker_run_start"
        );
        let run_started = Instant::now();
        let run_attempt = run_commands_for_project(
            &self.project_root,
            &self.project_label,
            &RunCommandsConfig {
                cache_root:      &self.cache_root,
                commands:        &self.commands,
                cache_retention: self.cache_retention,
                pause_state:     &self.pause_state,
            },
            &self.status_cache,
            &self.background_tx,
            &self.child_slot,
            origin,
        );
        // If `PauseState::project_pause` reports a mid-run pause,
        // `remember_catch_up` queues `project_root` in `catch_up` for resume
        // after its child was killed.
        if self.pause_state.project_pause(&self.project_root) == ProjectPause::Paused {
            remember_catch_up(&self.catch_up, &self.project_root);
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            path = %self.project_root.display(),
            origin = ?origin,
            duration_ms = tui_pane::perf_log_ms(run_started.elapsed().as_millis()),
            "lint_worker_run_complete"
        );
        if matches!(run_attempt, Ok(RunAttempt::Deferred)) {
            LintRunSchedule::Pending(scheduled.retry_after_deferral(self.timing, Instant::now()))
        } else {
            LintRunSchedule::Unscheduled
        }
    }
}

pub(super) enum SupervisorMsg {
    SyncProjects {
        projects: Vec<RegisterProjectRequest>,
    },
    RegisterProject {
        project: RegisterProjectRequest,
    },
    UnregisterProject {
        abs_path: AbsolutePath,
    },
    LintTriggered {
        trigger: DispatchedTrigger,
    },
    Pause,
    Resume,
    PauseProject {
        project_root: AbsolutePath,
    },
    ResumeProject {
        project_root: AbsolutePath,
    },
}

#[derive(Clone)]
pub struct RuntimeHandle {
    pub(super) supervisor_sender: StdSender<SupervisorMsg>,
    pub(super) pause_state:       Arc<PauseState>,
}

impl RuntimeHandle {
    pub fn sync_projects(&self, projects: Vec<RegisterProjectRequest>) {
        let _ = self
            .supervisor_sender
            .send(SupervisorMsg::SyncProjects { projects });
    }

    pub fn register_project(&self, project: RegisterProjectRequest) {
        let _ = self
            .supervisor_sender
            .send(SupervisorMsg::RegisterProject { project });
    }

    pub fn unregister_project(&self, abs_path: AbsolutePath) {
        let _ = self
            .supervisor_sender
            .send(SupervisorMsg::UnregisterProject { abs_path });
    }

    pub fn lint_trigger(&self, event: LintTriggerEvent) {
        let _ = self.supervisor_sender.send(SupervisorMsg::LintTriggered {
            trigger: DispatchedTrigger::now(event),
        });
    }

    /// Pause all lint work: kill every in-flight run and hold new runs until
    /// [`Self::resume`]. Projects whose runs are killed or whose triggers
    /// arrive while paused are remembered and re-linted on resume.
    pub fn pause(&self) {
        self.pause_state.pause_all();
        let _ = self.supervisor_sender.send(SupervisorMsg::Pause);
    }

    /// Resume lint work and re-dispatch the catch-up runs accumulated while
    /// paused (same `CatchUp` origin as the startup staleness sweep).
    pub fn resume(&self) {
        self.pause_state.resume_all();
        let _ = self.supervisor_sender.send(SupervisorMsg::Resume);
    }

    /// Pause lint work for one workspace or standalone package. The selected
    /// project root is held independently of the global pause toggle.
    pub fn pause_project(&self, project_root: AbsolutePath) {
        self.pause_state.pause_project(&project_root);
        let _ = self
            .supervisor_sender
            .send(SupervisorMsg::PauseProject { project_root });
    }

    /// Resume lint work for one workspace or standalone package. A global
    /// pause, when active, still holds this project's catch-up work.
    pub fn resume_project(&self, project_root: AbsolutePath) {
        self.pause_state.resume_project(&project_root);
        let _ = self
            .supervisor_sender
            .send(SupervisorMsg::ResumeProject { project_root });
    }

    pub fn global_pause(&self) -> LintPause { self.pause_state.global_pause() }

    pub fn project_pause(&self, project_root: &AbsolutePath) -> ProjectPause {
        self.pause_state.project_pause(project_root)
    }

    /// Schedule a lint run for a project the app's post-startup staleness
    /// check flagged (source newer than the last run, or never linted under
    /// immediate discovery). Routed through the same `LintTriggered` path as
    /// watcher events so the worker debounces and coalesces it normally.
    ///
    /// `SourceChangedAt` carries the newest source mtime from the check.
    /// The worker can adopt a foreign run that started after that change.
    /// `AtRequest` uses the time when the handle sends the request.
    pub fn request_startup_lint(
        &self,
        project_root: AbsolutePath,
        request_time: StartupLintRequestTime,
    ) {
        let event = LintTriggerEvent {
            project_root,
            trigger: LintTriggerKind::Startup,
            event_kind: LintEventKind::CreateOrModify,
        };
        let _ = self.supervisor_sender.send(SupervisorMsg::LintTriggered {
            trigger: DispatchedTrigger::changed_at(event, request_time),
        });
    }
}

pub enum SpawnResult {
    Disabled,
    Running {
        handle:     RuntimeHandle,
        #[cfg(test)]
        supervisor: JoinHandle<()>,
    },
}

pub fn spawn(
    cargo_port_config: &CargoPortConfig,
    background_tx: Sender<BackgroundMsg>,
) -> SpawnResult {
    let timing = LintTiming::from(&cargo_port_config.lint);
    spawn_with_timing(cargo_port_config, background_tx, timing)
}

pub(super) fn spawn_with_timing(
    cargo_port_config: &CargoPortConfig,
    background_tx: Sender<BackgroundMsg>,
    timing: LintTiming,
) -> SpawnResult {
    if !bool::from(cargo_port_config.lint.enabled) {
        return SpawnResult::Disabled;
    }

    let cache_root = paths::lint_runs_root_for(cargo_port_config);
    let cache_retention = match config::parse_cache_size(&cargo_port_config.lint.cache_size) {
        Ok(CacheRetentionPolicy::Limited { bytes, .. }) => CacheRetentionLimit::Bytes(bytes),
        Ok(CacheRetentionPolicy::Unlimited { .. }) | Err(_) => CacheRetentionLimit::Unlimited,
    };
    let lint = cargo_port_config.lint.clone();
    let (supervisor_sender, supervisor_receiver) = mpsc::channel();
    let pause_state = Arc::new(PauseState::default());
    let supervisor_pause_state = Arc::clone(&pause_state);
    let supervisor = thread::spawn(move || {
        supervisor_loop(
            &supervisor_receiver,
            &cache_root,
            &lint,
            cache_retention,
            &background_tx,
            &supervisor_pause_state,
            timing,
        );
    });
    #[cfg(not(test))]
    drop(supervisor);
    SpawnResult::Running {
        handle: RuntimeHandle {
            supervisor_sender,
            pause_state,
        },
        #[cfg(test)]
        supervisor,
    }
}

fn supervisor_loop(
    supervisor_receiver: &StdReceiver<SupervisorMsg>,
    cache_root: &AbsolutePath,
    lint: &LintConfig,
    cache_retention: CacheRetentionLimit,
    background_tx: &Sender<BackgroundMsg>,
    pause_state: &Arc<PauseState>,
    timing: LintTiming,
) {
    let mut workers: HashMap<AbsolutePath, ProjectWorker> = HashMap::new();
    // `status_cache` starts empty; `cached_status_for_project` reads disk on
    // a miss. `read_status_from_disk` excludes `LintRunStatus::Running` records
    // from the cached status and clears abandoned markers from disk.
    // The previous eager scan walked every cache subdirectory: roughly 8000
    // stale project keys after months of use delayed the supervisor's first
    // registration by about 2s.
    let status_cache: Arc<Mutex<HashMap<String, CachedLintStatus>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let catch_up: Arc<Mutex<HashSet<AbsolutePath>>> = Arc::new(Mutex::new(HashSet::new()));
    let worker_config = WorkerConfig {
        cache_root: cache_root.clone(),
        commands: lint.resolved_commands(),
        cache_retention,
        status_cache: Arc::clone(&status_cache),
        pause_state: Arc::clone(pause_state),
        catch_up: Arc::clone(&catch_up),
        timing,
    };

    loop {
        match supervisor_receiver.recv() {
            Ok(SupervisorMsg::SyncProjects { projects }) => {
                emit_current_statuses(&projects, &status_cache, cache_root, background_tx);
                let desired = desired_projects(lint, &projects);
                sync_persisted_project_pauses(pause_state, cache_root, desired.keys());
                reconcile_workers(
                    &mut workers,
                    desired,
                    &worker_config,
                    WorkerStart::Idle,
                    background_tx,
                );
            },
            Ok(SupervisorMsg::RegisterProject { project }) => {
                let abs_path = project.abs_path.clone();
                let eligibility = request::watch_eligibility(lint, &project);
                tracing::trace!(
                    target: PERF_LOG_TARGET,
                    path = %abs_path.display(),
                    label = %project.project_label,
                    accepted = eligibility == WatchEligibility::Eligible,
                    "lint_supervisor_register_project"
                );
                if eligibility == WatchEligibility::Eligible {
                    sync_persisted_project_pause(pause_state, cache_root, &abs_path);
                    workers.entry(abs_path.clone()).or_insert_with(|| {
                        spawn_project_worker(
                            project.project_label.clone(),
                            abs_path.clone(),
                            &worker_config,
                            WorkerStart::for_discovery(lint.on_discovery),
                            background_tx.clone(),
                        )
                    });
                }
                let _ = background_tx.send(BackgroundMsg::LintStartupStatus {
                    path:   abs_path.clone(),
                    status: cached_status_for_project(&status_cache, cache_root, &abs_path),
                });
            },
            Ok(SupervisorMsg::UnregisterProject { abs_path }) => {
                if let Some(worker) = workers.remove(&abs_path) {
                    stop_worker(worker);
                    let _ = background_tx.send(BackgroundMsg::LintStatus {
                        path:   abs_path,
                        status: LintStatus::NoLog,
                        origin: LintRunOrigin::Normal,
                    });
                }
            },
            Ok(SupervisorMsg::LintTriggered { trigger }) => dispatch_trigger(&workers, trigger),
            Ok(SupervisorMsg::Pause) => pause_all_workers(pause_state, &workers),
            Ok(SupervisorMsg::Resume) => resume_all_workers(pause_state, &catch_up, &workers),
            Ok(SupervisorMsg::PauseProject { project_root }) => {
                pause_project_workers(pause_state, &project_root, &workers);
            },
            Ok(SupervisorMsg::ResumeProject { project_root }) => {
                resume_project_workers(pause_state, &project_root, &catch_up, &workers);
            },
            Err(_) => {
                for (_, worker) in workers.drain() {
                    stop_worker(worker);
                }
                return;
            },
        }
    }
}

fn dispatch_trigger(workers: &HashMap<AbsolutePath, ProjectWorker>, trigger: DispatchedTrigger) {
    let event = &trigger.event;
    if let Some(worker) = workers.get(&event.project_root) {
        tracing::debug!(
            project_root = %event.project_root.display(),
            trigger = ?event.trigger,
            event_kind = ?event.event_kind,
            removal = matches!(event.event_kind, LintEventKind::Remove),
            "lint_supervisor_trigger_dispatch"
        );
        let _ = worker.trigger_tx.send(trigger);
    } else {
        tracing::warn!(
            project_root = %event.project_root.display(),
            trigger = ?event.trigger,
            event_kind = ?event.event_kind,
            removal = matches!(event.event_kind, LintEventKind::Remove),
            workers = workers.len(),
            "lint_supervisor_trigger_dropped_no_worker"
        );
    }
}

/// Refresh the in-memory project pause set from the markers belonging to the
/// projects a runtime now owns. A runtime swap starts with an empty set, so
/// this restores individual pauses before any new worker can run lint.
fn sync_persisted_project_pauses<'a>(
    pause_state: &PauseState,
    cache_root: &Path,
    project_roots: impl Iterator<Item = &'a AbsolutePath>,
) {
    let project_roots: HashSet<AbsolutePath> = project_roots.cloned().collect();
    let persisted_pauses: HashSet<AbsolutePath> = project_roots
        .iter()
        .filter(|project_root| {
            lint::persisted_project_pause_under(cache_root, project_root.as_path())
                == PersistedLintPause::Paused
        })
        .cloned()
        .collect();
    pause_state.replace_persisted_pauses(persisted_pauses);
}

/// Refresh one persisted project pause before its newly discovered worker can
/// start an immediate discovery lint.
fn sync_persisted_project_pause(
    pause_state: &PauseState,
    cache_root: &Path,
    project_root: &AbsolutePath,
) {
    match lint::persisted_project_pause_under(cache_root, project_root.as_path()) {
        PersistedLintPause::Paused => pause_state.pause_project(project_root),
        PersistedLintPause::Resumed => pause_state.resume_project(project_root),
    }
}

fn emit_current_statuses(
    projects: &[RegisterProjectRequest],
    status_cache: &Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    cache_root: &Path,
    background_tx: &Sender<BackgroundMsg>,
) {
    for request in projects {
        let _ = background_tx.send(BackgroundMsg::LintStartupStatus {
            path:   request.abs_path.clone(),
            status: cached_status_for_project(status_cache, cache_root, &request.abs_path),
        });
    }
}

fn cached_status_for_project(
    status_cache: &Arc<Mutex<HashMap<String, CachedLintStatus>>>,
    cache_root: &Path,
    project_root: &Path,
) -> CachedLintStatus {
    let key = paths::project_key(project_root);
    if let Ok(statuses) = status_cache.lock()
        && let Some(status) = statuses.get(&key)
    {
        return status.clone();
    }
    let status = lint::read_status_from_disk(cache_root, project_root);
    if let Ok(mut statuses) = status_cache.lock() {
        statuses.insert(key, status.clone());
    }
    status
}

pub(super) fn desired_projects(
    lint: &LintConfig,
    projects: &[RegisterProjectRequest],
) -> HashMap<AbsolutePath, RegisterProjectRequest> {
    projects
        .iter()
        .filter(|request| request::watch_eligibility(lint, request) == WatchEligibility::Eligible)
        .cloned()
        .map(|request| (request.abs_path.clone(), request))
        .collect()
}

/// Schedule a run for `trigger`, received at `now`. Coalescing keeps the later
/// deadline, so every trigger restarts the wait from its own arrival.
pub(super) fn schedule_lint_run(
    scheduled: LintRunSchedule,
    trigger: &DispatchedTrigger,
    timing: LintTiming,
    now: Instant,
) -> ScheduledLintRun {
    let next = ScheduledLintRun {
        deadline:     now + timing.debounce_for(&trigger.event),
        origin:       run_origin::lint_run_origin_for_trigger(&trigger.event),
        requested_at: trigger.requested_at,
    };
    match scheduled {
        LintRunSchedule::Unscheduled => next,
        LintRunSchedule::Pending(current) => current.coalesce(next),
    }
}

pub(super) fn reconcile_workers(
    workers: &mut HashMap<AbsolutePath, ProjectWorker>,
    desired: HashMap<AbsolutePath, RegisterProjectRequest>,
    config: &WorkerConfig,
    start: WorkerStart,
    background_tx: &Sender<BackgroundMsg>,
) {
    let stale: Vec<AbsolutePath> = workers
        .keys()
        .filter(|path| !desired.contains_key(*path))
        .cloned()
        .collect();
    for path in stale {
        if let Some(worker) = workers.remove(&path) {
            stop_worker(worker);
            let _ = background_tx.send(BackgroundMsg::LintStatus {
                path,
                status: LintStatus::NoLog,
                origin: LintRunOrigin::Normal,
            });
        }
    }
    for (path, request) in desired {
        workers.entry(path).or_insert_with(|| {
            spawn_project_worker(
                request.project_label,
                request.abs_path,
                config,
                start,
                background_tx.clone(),
            )
        });
    }
}

pub(super) fn stop_worker(worker: ProjectWorker) {
    worker.stop.store(true, Ordering::Relaxed);
    if let Ok(mut slot) = worker.child.lock()
        && let LintChildOwnership::Running(mut child) =
            std::mem::replace(&mut *slot, LintChildOwnership::Idle)
    {
        tui_pane::kill_child_tree(&mut child);
    }
    drop(worker.trigger_tx);
    let _ = worker.handle.join();
}

/// Stop the shell and its Cargo and rustc processes when lint pauses.
/// `PauseState` keeps the worker thread idle until lint resumes.
fn kill_worker_child(child: &ChildSlot) {
    if let Ok(mut slot) = child.lock()
        && let LintChildOwnership::Running(mut running_child) =
            std::mem::replace(&mut *slot, LintChildOwnership::Idle)
    {
        tui_pane::kill_child_tree(&mut running_child);
    }
}

/// Record `project_root` for the resume catch-up sweep. Called when a run is
/// held back because lint is paused, or when a pause kills a run mid-flight.
fn remember_catch_up(catch_up: &Mutex<HashSet<AbsolutePath>>, project_root: &AbsolutePath) {
    if let Ok(mut pending) = catch_up.lock() {
        pending.insert(project_root.clone());
    }
}

/// Enter the global paused state: stop every worker and kill in-flight runs.
fn pause_all_workers(pause_state: &PauseState, workers: &HashMap<AbsolutePath, ProjectWorker>) {
    pause_state.pause_all();
    for worker in workers.values() {
        kill_worker_child(&worker.child);
    }
}

/// Pause one lint-owning project while leaving every other worker runnable.
fn pause_project_workers(
    pause_state: &PauseState,
    project_root: &AbsolutePath,
    workers: &HashMap<AbsolutePath, ProjectWorker>,
) {
    pause_state.pause_project(project_root);
    if let Some(worker) = workers.get(project_root) {
        kill_worker_child(&worker.child);
    }
}

/// Leave the global paused state and resume projects that have no individual
/// pause marker.
fn resume_all_workers(
    pause_state: &PauseState,
    catch_up: &Mutex<HashSet<AbsolutePath>>,
    workers: &HashMap<AbsolutePath, ProjectWorker>,
) {
    pause_state.resume_all();
    resume_catch_up_workers(pause_state, catch_up, workers);
}

/// Leave one project's paused state. A global pause still keeps its catch-up
/// run queued until all lints resume.
fn resume_project_workers(
    pause_state: &PauseState,
    project_root: &AbsolutePath,
    catch_up: &Mutex<HashSet<AbsolutePath>>,
    workers: &HashMap<AbsolutePath, ProjectWorker>,
) {
    pause_state.resume_project(project_root);
    resume_catch_up_workers(pause_state, catch_up, workers);
}

/// Re-dispatch remembered work when its project is no longer paused. Catch-up
/// work for another individually paused project remains queued.
fn resume_catch_up_workers(
    pause_state: &PauseState,
    catch_up: &Mutex<HashSet<AbsolutePath>>,
    workers: &HashMap<AbsolutePath, ProjectWorker>,
) {
    let pending = catch_up
        .lock()
        .map_or_default(|mut set| std::mem::take(&mut *set));
    for project_root in pending {
        if pause_state.project_pause(&project_root) == ProjectPause::Paused {
            remember_catch_up(catch_up, &project_root);
            continue;
        }
        if let Some(worker) = workers.get(&project_root) {
            let _ = worker
                .trigger_tx
                .send(DispatchedTrigger::now(LintTriggerEvent {
                    project_root,
                    trigger: LintTriggerKind::Startup,
                    event_kind: LintEventKind::CreateOrModify,
                }));
        }
    }
}

/// Owned per-worker state. Built by [`spawn_project_worker`] and moved into the
/// worker thread, which drives [`WorkerContext::run`] until the channel closes
/// or `stop` is set.
fn spawn_project_worker(
    project_label: String,
    project_root: AbsolutePath,
    config: &WorkerConfig,
    start: WorkerStart,
    background_tx: Sender<BackgroundMsg>,
) -> ProjectWorker {
    let stop = Arc::new(AtomicBool::new(false));
    let child: ChildSlot = Arc::new(Mutex::new(LintChildOwnership::Idle));
    let (trigger_tx, trigger_rx) = mpsc::channel::<DispatchedTrigger>();
    let context = WorkerContext {
        project_root,
        project_label,
        cache_root: config.cache_root.clone(),
        commands: config.commands.clone(),
        cache_retention: config.cache_retention,
        status_cache: Arc::clone(&config.status_cache),
        child_slot: Arc::clone(&child),
        background_tx,
        pause_state: Arc::clone(&config.pause_state),
        catch_up: Arc::clone(&config.catch_up),
        stop: Arc::clone(&stop),
        trigger_rx,
        start,
        timing: config.timing,
    };
    let handle = thread::spawn(move || context.run());
    ProjectWorker {
        stop,
        trigger_tx,
        child,
        handle,
    }
}

/// The terminal status of a run that started at or after `requested_at`, and
/// so saw every change the request was scheduled for. A `Running` or missing
/// `latest.json` once the lock frees means its holder died or was paused
/// mid-run, which covers nothing.
fn covering_status(
    cache_root: &Path,
    project_root: &Path,
    requested_at: DateTime<FixedOffset>,
) -> ForeignLintCoverage {
    let LatestLintRecord::Readable(run) =
        latest_lint_record::read_latest_file(&paths::latest_path_under(cache_root, project_root))
    else {
        return ForeignLintCoverage::DoesNotCoverRequest;
    };
    if matches!(run.status, LintRunStatus::Running) {
        return ForeignLintCoverage::DoesNotCoverRequest;
    }
    let Ok(started_at) = parse_rfc3339_timestamp(&run.started_at) else {
        return ForeignLintCoverage::DoesNotCoverRequest;
    };
    if started_at >= requested_at {
        ForeignLintCoverage::CoversRequest(status::parse_run(&run))
    } else {
        ForeignLintCoverage::DoesNotCoverRequest
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
#[allow(clippy::panic, reason = "tests should panic on unexpected values")]
mod tests {
    use std::time::Duration;

    use chrono::Local;
    use crossbeam_channel::RecvTimeoutError;
    use notify::event::DataChange;
    use notify::event::EventKind;
    use notify::event::ModifyKind;
    use notify::event::RemoveKind;
    use tempfile::TempDir;

    use super::*;
    use crate::channel;
    use crate::channel::Receiver;
    use crate::config::CargoPortConfig;
    use crate::config::LintIndicator;
    use crate::lint::LintRun;
    use crate::lint::LintTriggerDecision;
    use crate::lint::constants::DEFER_EXIT_CODE;
    use crate::lint::history;
    use crate::lint::latest_lint_record::write_latest_under;
    use crate::lint::trigger::LintEventKind::CreateOrModify;
    use crate::lint::trigger::LintEventKind::Remove;
    use crate::lint::trigger::LintTriggerKind::RustSource;
    use crate::lint::trigger::LintTriggerKind::Startup;

    fn request(path: &str, abs_path: &Path) -> RegisterProjectRequest {
        RegisterProjectRequest::new(path, AbsolutePath::from(abs_path))
    }

    impl RuntimeHandle {
        /// Spawn a runtime whose workers debounce and poll on `LintTiming::for_test`.
        pub(crate) fn spawn_for_test(
            cargo_port_config: &CargoPortConfig,
            background_tx: Sender<BackgroundMsg>,
        ) -> SpawnResult {
            spawn_with_timing(cargo_port_config, background_tx, LintTiming::for_test())
        }

        /// Wait for worker initialization and inspect its actual initial schedule.
        pub(crate) fn assert_idle_worker_for_test(&self, project_root: &Path) {
            let (starts, _) = self
                .pause_state
                .worker_started
                .wait_timeout_while(
                    self.pause_state
                        .worker_starts
                        .lock()
                        .expect("worker starts lock"),
                    Duration::from_secs(5),
                    |starts| !starts.contains_key(project_root),
                )
                .expect("worker startup signal");
            assert!(
                matches!(starts.get(project_root), Some(WorkerStart::Idle)),
                "worker should initialize without a scheduled lint: {}",
                project_root.display()
            );
            drop(starts);
        }
    }

    impl SpawnResult {
        pub(crate) fn expect_handle(self) -> RuntimeHandle {
            match self {
                Self::Running { handle, .. } => handle,
                Self::Disabled => panic!("expected a running lint runtime"),
            }
        }
    }

    #[test]
    fn normal_trigger_overrides_pending_startup_origin() {
        let project_root = AbsolutePath::from(Path::new("/tmp/demo"));
        let startup = LintTriggerEvent {
            project_root: project_root.clone(),
            trigger:      Startup,
            event_kind:   CreateOrModify,
        };
        let source = LintTriggerEvent {
            project_root,
            trigger: RustSource,
            event_kind: CreateOrModify,
        };

        let startup = DispatchedTrigger::now(startup);
        let source = DispatchedTrigger::now(source);
        let timing = production_timing(0);
        let now = Instant::now();
        let scheduled = schedule_lint_run(LintRunSchedule::Unscheduled, &startup, timing, now);
        assert_eq!(scheduled.origin, LintRunOrigin::CatchUp);
        let scheduled =
            schedule_lint_run(LintRunSchedule::Pending(scheduled), &source, timing, now);
        assert_eq!(scheduled.origin, LintRunOrigin::Normal);
        assert_eq!(
            scheduled.requested_at, source.requested_at,
            "a coalesced run is requested as of its newest trigger"
        );
    }

    /// Production timing with `idle_before_lint_secs` set.
    fn production_timing(idle_before_lint_secs: u64) -> LintTiming {
        LintTiming::from(&LintConfig {
            idle_before_lint_secs,
            ..LintConfig::default()
        })
    }

    fn rust_source_trigger(event_kind: LintEventKind) -> DispatchedTrigger {
        DispatchedTrigger::now(LintTriggerEvent {
            project_root: AbsolutePath::from(Path::new("/tmp/demo")),
            trigger: RustSource,
            event_kind,
        })
    }

    #[test]
    fn zero_idle_keeps_the_debounces() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        let source_path = project_dir.path().join("src/lib.rs");
        let debounce_for = |event_kind| {
            let LintTriggerDecision::Trigger(trigger) =
                lint::classify_event_path(project_dir.path(), event_kind, &source_path)
            else {
                panic!("source trigger");
            };
            production_timing(0).debounce_for(&trigger)
        };

        assert_eq!(
            debounce_for(EventKind::Remove(RemoveKind::File)),
            DELETE_LINT_DEBOUNCE
        );
        assert_eq!(
            debounce_for(EventKind::Modify(ModifyKind::Data(DataChange::Any))),
            LINT_DEBOUNCE
        );
    }

    #[test]
    fn edit_waits_out_the_idle_time() {
        let timing = LintTiming::from(&LintConfig::default());
        let now = Instant::now();

        let scheduled = schedule_lint_run(
            LintRunSchedule::Unscheduled,
            &rust_source_trigger(CreateOrModify),
            timing,
            now,
        );

        assert_eq!(
            scheduled.deadline,
            now + Duration::from_secs(LintConfig::default().idle_before_lint_secs)
        );
    }

    #[test]
    fn edit_inside_the_wait_restarts_it() {
        let timing = LintTiming::from(&LintConfig::default());
        let idle = Duration::from_secs(LintConfig::default().idle_before_lint_secs);
        let first_edit = Instant::now();
        let second_edit = first_edit + idle / 2;

        let scheduled = schedule_lint_run(
            LintRunSchedule::Unscheduled,
            &rust_source_trigger(CreateOrModify),
            timing,
            first_edit,
        );
        let scheduled = schedule_lint_run(
            LintRunSchedule::Pending(scheduled),
            &rust_source_trigger(CreateOrModify),
            timing,
            second_edit,
        );

        assert_eq!(scheduled.deadline, second_edit + idle);
    }

    #[test]
    fn removal_waits_for_the_longer_of_idle_and_delete_debounce() {
        let shorter_idle = production_timing(1);
        let longer_idle = LintTiming::from(&LintConfig::default());
        let removal = rust_source_trigger(Remove);

        assert_eq!(
            shorter_idle.debounce_for(&removal.event),
            DELETE_LINT_DEBOUNCE
        );
        assert_eq!(
            longer_idle.debounce_for(&removal.event),
            Duration::from_secs(LintConfig::default().idle_before_lint_secs)
        );
    }

    #[test]
    fn startup_trigger_ignores_the_idle_time() {
        let timing = LintTiming::from(&LintConfig::default());
        let startup = DispatchedTrigger::now(LintTriggerEvent {
            project_root: AbsolutePath::from(Path::new("/tmp/demo")),
            trigger:      Startup,
            event_kind:   CreateOrModify,
        });
        let now = Instant::now();

        let scheduled = schedule_lint_run(LintRunSchedule::Unscheduled, &startup, timing, now);

        assert_eq!(scheduled.deadline, now + LINT_DEBOUNCE);
    }

    #[test]
    fn deferral_retries_after_the_longer_of_idle_and_defer_retry() {
        let deferred_at = Instant::now();
        let without_idle = production_timing(0);
        let scheduled = schedule_lint_run(
            LintRunSchedule::Unscheduled,
            &rust_source_trigger(CreateOrModify),
            without_idle,
            deferred_at,
        );

        let retry = scheduled.retry_after_deferral(without_idle, deferred_at);
        assert_eq!(
            retry.deadline,
            deferred_at + DEFER_RETRY,
            "idle 0 still waits DEFER_RETRY"
        );
        assert_eq!(retry.origin, scheduled.origin);
        assert_eq!(
            retry.requested_at, scheduled.requested_at,
            "the retry is still requested as of the original change"
        );

        let longer_idle = production_timing(DEFER_RETRY.as_secs() * 2);
        assert_eq!(
            scheduled
                .retry_after_deferral(longer_idle, deferred_at)
                .deadline,
            deferred_at + DEFER_RETRY * 2
        );

        let coalesced = schedule_lint_run(
            LintRunSchedule::Pending(retry),
            &rust_source_trigger(CreateOrModify),
            without_idle,
            deferred_at + LINT_DEBOUNCE,
        );
        assert_eq!(
            coalesced.deadline, retry.deadline,
            "an edit during the wait coalesces and keeps the later deadline"
        );
    }

    /// A project, a temp cache root, and a config that lints the project with
    /// one `echo` command.
    fn single_project_fixture() -> (TempDir, TempDir, CargoPortConfig) {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec![project_dir.path().to_string_lossy().to_string()];
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];
        (project_dir, cache_dir, cargo_port_config)
    }

    fn foreign_run(status: LintRunStatus, started_at: DateTime<FixedOffset>) -> LintRun {
        LintRun {
            run_id: "foreign-run".to_string(),
            started_at: started_at.to_rfc3339(),
            finished_at: if matches!(status, LintRunStatus::Running) {
                LintRunFinishTime::NotRecorded
            } else {
                LintRunFinishTime::Recorded(Local::now().to_rfc3339())
            },
            duration_ms: LintRunDuration::NotRecorded,
            status,
            commands: Vec::new(),
            archive_bytes: 0,
        }
    }

    enum StatusMatch {
        Matched,
        KeepWaiting,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum StatusWait {
        Matched,
        EndedWithoutMatch,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum ExpectedStatusObservation {
        Pending,
        Observed,
    }

    fn match_running(status: &LintStatus) -> StatusMatch {
        match status {
            LintStatus::Running(..) => StatusMatch::Matched,
            _ => StatusMatch::KeepWaiting,
        }
    }

    fn match_passed(status: &LintStatus) -> StatusMatch {
        match status {
            LintStatus::Passed(_) => StatusMatch::Matched,
            _ => StatusMatch::KeepWaiting,
        }
    }

    fn match_waiting(status: &LintStatus) -> StatusMatch {
        match status {
            LintStatus::Waiting => StatusMatch::Matched,
            _ => StatusMatch::KeepWaiting,
        }
    }

    fn wait_for_status(
        background_rx: &Receiver<BackgroundMsg>,
        project_root: &Path,
        matches_status: impl Fn(&LintStatus) -> StatusMatch,
    ) -> StatusWait {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus { path, status, .. })
                    if path.as_path() == project_root
                        && matches!(matches_status(&status), StatusMatch::Matched) =>
                {
                    return StatusWait::Matched;
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    return StatusWait::EndedWithoutMatch;
                },
            }
        }
        StatusWait::EndedWithoutMatch
    }

    #[derive(Debug)]
    enum NextLintStatus {
        Received(LintStatus),
        TimedOut,
        Disconnected,
    }

    /// Read the next status for `project_root` from the background channel.
    fn next_status(background_rx: &Receiver<BackgroundMsg>, project_root: &Path) -> NextLintStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus { path, status, .. })
                    if path.as_path() == project_root =>
                {
                    return NextLintStatus::Received(status);
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout) => return NextLintStatus::TimedOut,
                Err(RecvTimeoutError::Disconnected) => return NextLintStatus::Disconnected,
            }
        }
    }

    fn spawn_registered(
        cargo_port_config: &CargoPortConfig,
        project_root: &Path,
    ) -> (RuntimeHandle, Receiver<BackgroundMsg>) {
        let (background_tx, background_rx) = channel::unbounded();
        let spawn = RuntimeHandle::spawn_for_test(cargo_port_config, background_tx);
        let runtime = spawn.expect_handle();
        let request = request("~/rust/demo", project_root);
        runtime.sync_projects(vec![request.clone()]);
        runtime.register_project(request);
        (runtime, background_rx)
    }

    fn source_trigger(runtime: &RuntimeHandle, project_root: &Path) {
        runtime.lint_trigger(LintTriggerEvent {
            project_root: AbsolutePath::from(project_root),
            trigger:      RustSource,
            event_kind:   CreateOrModify,
        });
    }

    /// Simulate another cargo-port instance mid-run: it holds the run lock and
    /// its `Running` marker is on disk. `trigger` then asks this instance for a
    /// lint. Returns once this instance's worker is waiting on the foreign run.
    fn trigger_behind_foreign_run(
        cargo_port_config: &CargoPortConfig,
        project_root: &Path,
        foreign_started_at: DateTime<FixedOffset>,
        trigger: impl FnOnce(&RuntimeHandle, &Path),
    ) -> (HeldRunLock, RuntimeHandle, Receiver<BackgroundMsg>) {
        let cache_root = paths::lint_runs_root_for(cargo_port_config);
        let RunLockAttempt::Acquired(foreign_lock) =
            run_lock::try_acquire(cache_root.as_path(), project_root).expect("lock io")
        else {
            panic!("lock is free");
        };
        write_latest_under(
            cache_root.as_path(),
            project_root,
            &foreign_run(LintRunStatus::Running, foreign_started_at),
        )
        .expect("write foreign running marker");

        let (runtime, background_rx) = spawn_registered(cargo_port_config, project_root);
        trigger(&runtime, project_root);
        assert_eq!(
            wait_for_status(&background_rx, project_root, match_running),
            StatusWait::Matched,
            "a worker waiting on a foreign run should show it as running"
        );
        (foreign_lock, runtime, background_rx)
    }

    #[test]
    fn waiting_worker_adopts_a_foreign_run_that_started_after_its_trigger() {
        let (project_dir, _cache_dir, cargo_port_config) = single_project_fixture();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let (foreign_lock, _runtime, background_rx) = trigger_behind_foreign_run(
            &cargo_port_config,
            project_dir.path(),
            Local::now().fixed_offset(),
            source_trigger,
        );

        write_latest_under(
            cache_root.as_path(),
            project_dir.path(),
            &foreign_run(LintRunStatus::Passed, Local::now().fixed_offset()),
        )
        .expect("write foreign terminal run");
        drop(foreign_lock);

        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_passed),
            StatusWait::Matched,
            "the waiting worker should publish the foreign result"
        );
        let history = history::read_history_under(cache_root.as_path(), project_dir.path());
        assert!(
            history.iter().all(|run| run.run_id == "foreign-run"),
            "adopting a foreign run must not run the lint commands again: {history:?}"
        );
    }

    #[test]
    fn waiting_worker_runs_when_the_foreign_run_predates_its_trigger() {
        let (project_dir, _cache_dir, cargo_port_config) = single_project_fixture();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let foreign_started_at = Local::now().fixed_offset() - chrono::Duration::seconds(5);
        let (foreign_lock, _runtime, background_rx) = trigger_behind_foreign_run(
            &cargo_port_config,
            project_dir.path(),
            foreign_started_at,
            source_trigger,
        );

        write_latest_under(
            cache_root.as_path(),
            project_dir.path(),
            &foreign_run(LintRunStatus::Passed, foreign_started_at),
        )
        .expect("write foreign terminal run");
        drop(foreign_lock);

        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_passed),
            StatusWait::Matched,
            "the waiting worker should finish its own run"
        );
        let history = history::read_history_under(cache_root.as_path(), project_dir.path());
        assert_eq!(
            history.len(),
            1,
            "a foreign run that started before the trigger does not cover it"
        );
        assert_ne!(history[0].run_id, "foreign-run");
    }

    #[test]
    fn startup_lint_adopts_a_foreign_run_that_started_after_the_source_change() {
        // `foreign_started_at` follows `source_changed_at`: another instance
        // began linting after the edit. The `RuntimeHandle::request_startup_lint`
        // call models this instance restarting and its staleness check
        // requesting the same lint.
        let (project_dir, _cache_dir, cargo_port_config) = single_project_fixture();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let source_changed_at = SystemTime::now() - Duration::from_secs(10);
        let foreign_started_at = Local::now().fixed_offset() - chrono::Duration::seconds(5);
        let (foreign_lock, _runtime, background_rx) = trigger_behind_foreign_run(
            &cargo_port_config,
            project_dir.path(),
            foreign_started_at,
            |runtime, project_root| {
                runtime.request_startup_lint(
                    AbsolutePath::from(project_root),
                    StartupLintRequestTime::SourceChangedAt(source_changed_at),
                );
            },
        );

        write_latest_under(
            cache_root.as_path(),
            project_dir.path(),
            &foreign_run(LintRunStatus::Passed, foreign_started_at),
        )
        .expect("write foreign terminal run");
        drop(foreign_lock);

        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_passed),
            StatusWait::Matched,
            "the waiting worker should publish the foreign result"
        );
        let history = history::read_history_under(cache_root.as_path(), project_dir.path());
        assert!(
            history.iter().all(|run| run.run_id == "foreign-run"),
            "a foreign run that started after the source change covers the startup lint: \
             {history:?}"
        );
    }

    #[test]
    fn another_instance_does_not_adopt_a_deferral() {
        let (project_dir, _cache_dir, cargo_port_config) = single_project_fixture();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let prior_started_at = Local::now().fixed_offset() - chrono::Duration::seconds(5);
        write_latest_under(
            cache_root.as_path(),
            project_dir.path(),
            &foreign_run(LintRunStatus::Passed, prior_started_at),
        )
        .expect("write prior run");
        // `requested_at` follows `prior_started_at`, so `covering_status` must
        // reject the restored prior record for the waiting instance.
        let requested_at = prior_started_at + chrono::Duration::seconds(1);
        let (background_tx, _background_rx) = channel::unbounded();
        let pause_state = PauseState::default();

        let run_attempt = run_commands_for_project(
            project_dir.path(),
            "~/rust/demo",
            &RunCommandsConfig {
                cache_root:      cache_root.as_path(),
                commands:        &[LintCommandConfig {
                    name:    "policy".to_string(),
                    command: format!("exit {DEFER_EXIT_CODE}"),
                }],
                cache_retention: CacheRetentionLimit::Unlimited,
                pause_state:     &pause_state,
            },
            &Arc::new(Mutex::new(HashMap::new())),
            &background_tx,
            &Arc::new(Mutex::new(LintChildOwnership::Idle)),
            LintRunOrigin::Normal,
        )
        .expect("run commands");

        assert_eq!(run_attempt, RunAttempt::Deferred);
        assert!(
            matches!(
                covering_status(cache_root.as_path(), project_dir.path(), requested_at),
                ForeignLintCoverage::DoesNotCoverRequest
            ),
            "the restored latest.json predates the request, so it covers nothing"
        );
    }

    /// The retry reaching `Running` also shows the run lock was released when
    /// the deferred `run_due` returned: a held lock keeps `claim_run` waiting.
    #[test]
    fn status_reads_waiting_until_the_retry_runs() {
        let (project_dir, _cache_dir, mut cargo_port_config) = single_project_fixture();
        // `cargo_port_config.lint.commands` creates the deferred file and exits
        // with `DEFER_EXIT_CODE` once; subsequent calls find that file and pass.
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "defer-once".to_string(),
            command: format!(
                "test -f \"$LINT_OUTPUT_DIR/deferred\" || \
                 {{ touch \"$LINT_OUTPUT_DIR/deferred\"; exit {DEFER_EXIT_CODE}; }}"
            ),
        }];
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let (runtime, background_rx) = spawn_registered(&cargo_port_config, project_dir.path());
        source_trigger(&runtime, project_dir.path());

        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_waiting),
            StatusWait::Matched,
            "a deferred run should show Waiting"
        );
        let next = next_status(&background_rx, project_dir.path());
        assert!(
            matches!(next, NextLintStatus::Received(LintStatus::Running(..))),
            "Waiting should hold until the retry starts: {next:?}"
        );
        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_passed),
            StatusWait::Matched,
            "the retry should pass"
        );
        let history = history::read_history_under(cache_root.as_path(), project_dir.path());
        assert_eq!(
            history.len(),
            1,
            "only the retry leaves a history entry: {history:?}"
        );
    }

    #[test]
    fn restart_relints_a_run_interrupted_by_exit() {
        // `write_latest_under` leaves a `LintRunStatus::Running` record without
        // a held `HeldRunLock` to model a previous process exiting mid-run.
        let (project_dir, _cache_dir, cargo_port_config) = single_project_fixture();
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        write_latest_under(
            cache_root.as_path(),
            project_dir.path(),
            &foreign_run(
                LintRunStatus::Running,
                Local::now().fixed_offset() - chrono::Duration::seconds(5),
            ),
        )
        .expect("write stranded running marker");

        let (runtime, background_rx) = spawn_registered(&cargo_port_config, project_dir.path());
        runtime.request_startup_lint(
            AbsolutePath::from(project_dir.path()),
            StartupLintRequestTime::SourceChangedAt(SystemTime::now() - Duration::from_secs(10)),
        );

        assert_eq!(
            wait_for_status(&background_rx, project_dir.path(), match_passed),
            StatusWait::Matched,
            "the restarted instance should finish the interrupted lint"
        );
        let history = history::read_history_under(cache_root.as_path(), project_dir.path());
        assert!(
            history
                .iter()
                .any(|run| run.run_id != "foreign-run"
                    && matches!(run.status, LintRunStatus::Passed)),
            "the interrupted lint must run again, not be adopted: {history:?}"
        );
    }

    #[test]
    fn desired_projects_removes_unwanted_entries() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let lint = LintConfig {
            enabled: LintIndicator::Enabled,
            include: vec!["~/rust/demo".to_string()],
            exclude: vec!["~/rust/demo/excluded".to_string()],
            commands: Vec::new(),
            ..LintConfig::default()
        };

        let desired = desired_projects(
            &lint,
            &[
                request("~/rust/demo", project_dir.path()),
                request("~/rust/demo/excluded", project_dir.path()),
                request("~/rust/not-rust", project_dir.path()),
            ],
        );

        assert_eq!(desired.len(), 1);
        assert!(desired.contains_key(project_dir.path()));
    }

    #[test]
    fn main_watcher_trigger_source_schedules_lint_runs() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        std::fs::create_dir_all(project_dir.path().join("src")).expect("create src");
        std::fs::write(project_dir.path().join("src/lib.rs"), "pub fn demo() {}\n")
            .expect("write src");

        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec!["~/rust/demo".to_string()];
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = RuntimeHandle::spawn_for_test(&cargo_port_config, background_tx);
        let runtime = spawn.expect_handle();
        let request = request("~/rust/demo", project_dir.path());
        runtime.sync_projects(vec![request.clone()]);
        runtime.register_project(request);
        runtime.lint_trigger(LintTriggerEvent {
            project_root: AbsolutePath::from(project_dir.path()),
            trigger:      RustSource,
            event_kind:   CreateOrModify,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observation = ExpectedStatusObservation::Pending;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus {
                    path,
                    status,
                    origin,
                }) if path.as_path() == project_dir.path()
                    && matches!(status, LintStatus::Passed(_))
                    && origin == LintRunOrigin::Normal =>
                {
                    observation = ExpectedStatusObservation::Observed;
                    break;
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    break;
                },
            }
        }

        assert_eq!(
            observation,
            ExpectedStatusObservation::Observed,
            "expected watcher-originated lint trigger to run lint"
        );
    }

    #[test]
    fn trigger_while_paused_publishes_stale_without_running() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");

        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec!["~/rust/demo".to_string()];
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = RuntimeHandle::spawn_for_test(&cargo_port_config, background_tx);
        let runtime = spawn.expect_handle();
        let request = request("~/rust/demo", project_dir.path());
        runtime.sync_projects(vec![request.clone()]);
        runtime.register_project(request);
        runtime.pause();
        runtime.lint_trigger(LintTriggerEvent {
            project_root: AbsolutePath::from(project_dir.path()),
            trigger:      RustSource,
            event_kind:   CreateOrModify,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observation = ExpectedStatusObservation::Pending;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus { path, status, .. })
                    if path.as_path() == project_dir.path() =>
                {
                    assert!(
                        !matches!(status, LintStatus::Running(..) | LintStatus::Passed(_)),
                        "a paused trigger must not start or finish a run, got {status:?}"
                    );
                    if matches!(status, LintStatus::Stale) {
                        observation = ExpectedStatusObservation::Observed;
                        break;
                    }
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }

        assert_eq!(
            observation,
            ExpectedStatusObservation::Observed,
            "a trigger that arrives while paused should publish Stale"
        );
    }

    #[test]
    fn sync_projects_hydrates_terminal_cache_without_running_discovery_lint() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec![project_dir.path().to_string_lossy().to_string()];
        cargo_port_config.lint.on_discovery = DiscoveryLint::Immediate;
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];
        let cache_root = paths::lint_runs_root_for(&cargo_port_config);
        let finished_at = Local::now().to_rfc3339();
        let cached_run = LintRun {
            run_id:        tui_pane::ascii_filename_component(&finished_at),
            started_at:    finished_at.clone(),
            finished_at:   LintRunFinishTime::Recorded(finished_at),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(1),
            status:        LintRunStatus::Passed,
            commands:      Vec::new(),
            archive_bytes: 0,
        };
        write_latest_under(cache_root.as_path(), project_dir.path(), &cached_run)
            .expect("write cached latest");

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = spawn(&cargo_port_config, background_tx);
        let SpawnResult::Running {
            handle: runtime,
            supervisor,
        } = spawn
        else {
            panic!("expected a running lint runtime");
        };
        runtime.sync_projects(vec![request("~/rust/demo", project_dir.path())]);

        runtime.assert_idle_worker_for_test(project_dir.path());
        drop(runtime);
        supervisor.join().expect("supervisor exits");
        let mut observation = ExpectedStatusObservation::Pending;
        for message in background_rx.try_iter() {
            match message {
                BackgroundMsg::LintStartupStatus { path, status }
                    if path.as_path() == project_dir.path()
                        && matches!(status.clone().into_lint_status(), LintStatus::Passed(_)) =>
                {
                    observation = ExpectedStatusObservation::Observed;
                },
                BackgroundMsg::LintStatus { path, status, .. }
                    if path.as_path() == project_dir.path() =>
                {
                    panic!("sync should not run lint command, got {status:?}");
                },
                _ => {},
            }
        }

        assert_eq!(
            observation,
            ExpectedStatusObservation::Observed,
            "sync should publish the cached terminal startup lint status"
        );
    }

    #[test]
    fn sync_projects_defers_lint_even_when_immediate_and_uncached() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec![project_dir.path().to_string_lossy().to_string()];
        cargo_port_config.lint.on_discovery = DiscoveryLint::Immediate;
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = spawn(&cargo_port_config, background_tx);
        let SpawnResult::Running {
            handle: runtime,
            supervisor,
        } = spawn
        else {
            panic!("expected a running lint runtime");
        };
        runtime.sync_projects(vec![request("~/rust/demo", project_dir.path())]);

        runtime.assert_idle_worker_for_test(project_dir.path());
        drop(runtime);
        supervisor.join().expect("supervisor exits");
        let mut observation = ExpectedStatusObservation::Pending;
        for message in background_rx.try_iter() {
            match message {
                BackgroundMsg::LintStartupStatus { path, status }
                    if path.as_path() == project_dir.path()
                        && matches!(status, CachedLintStatus::NoLog) =>
                {
                    observation = ExpectedStatusObservation::Observed;
                },
                BackgroundMsg::LintStatus { path, status, .. }
                    if path.as_path() == project_dir.path() =>
                {
                    panic!("sync should not run lint command, got {status:?}");
                },
                _ => {},
            }
        }

        assert_eq!(
            observation,
            ExpectedStatusObservation::Observed,
            "sync should hydrate the uncached startup status as NoLog"
        );
    }

    #[test]
    fn register_project_honors_immediate_discovery_lint() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let mut cargo_port_config = CargoPortConfig::default();
        cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
        cargo_port_config.lint.enabled = LintIndicator::Enabled;
        cargo_port_config.lint.include = vec![project_dir.path().to_string_lossy().to_string()];
        cargo_port_config.lint.on_discovery = DiscoveryLint::Immediate;
        cargo_port_config.lint.commands = vec![LintCommandConfig {
            name:    "echo".to_string(),
            command: "echo lint ok".to_string(),
        }];

        let (background_tx, background_rx) = channel::unbounded();
        let spawn = spawn(&cargo_port_config, background_tx);
        let runtime = spawn.expect_handle();
        runtime.register_project(request("~/rust/demo", project_dir.path()));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observation = ExpectedStatusObservation::Pending;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match background_rx.recv_timeout(remaining) {
                Ok(BackgroundMsg::LintStatus {
                    path,
                    status,
                    origin,
                }) if path.as_path() == project_dir.path()
                    && matches!(status, LintStatus::Passed(_))
                    && origin == LintRunOrigin::Normal =>
                {
                    observation = ExpectedStatusObservation::Observed;
                    break;
                },
                Ok(_) => {},
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }

        assert_eq!(
            observation,
            ExpectedStatusObservation::Observed,
            "new project discovery should still honor immediate lint runs"
        );
    }

    #[test]
    fn reconcile_workers_stops_stale_threads() {
        let cache_dir = tempfile::tempdir().expect("cache directory");
        let path = "/tmp/demo".into();
        let mut workers = HashMap::new();
        let (worker, exited) = dummy_worker();
        workers.insert(path, worker);
        let (background_tx, background_rx) = channel::unbounded();
        let config = WorkerConfig {
            cache_root:      cache_dir.path().into(),
            commands:        Vec::new(),
            cache_retention: CacheRetentionLimit::Unlimited,
            status_cache:    Arc::new(Mutex::new(HashMap::new())),
            pause_state:     Arc::new(PauseState::default()),
            catch_up:        Arc::new(Mutex::new(HashSet::new())),
            timing:          LintTiming::for_test(),
        };

        reconcile_workers(
            &mut workers,
            HashMap::new(),
            &config,
            WorkerStart::Idle,
            &background_tx,
        );

        assert!(workers.is_empty());
        assert!(exited.load(Ordering::Relaxed));
        assert!(matches!(
            background_rx.try_recv(),
            Ok(BackgroundMsg::LintStatus {
                status: LintStatus::NoLog,
                ..
            })
        ));
    }

    #[test]
    fn run_now_worker_start_creates_worker() {
        let cache_dir = tempfile::tempdir().expect("cache directory");
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let request = request("~/rust/demo", project_dir.path());
        let desired = HashMap::from([(AbsolutePath::from(project_dir.path()), request)]);

        let mut workers = HashMap::new();
        let (background_tx, _) = channel::unbounded();
        let config = WorkerConfig {
            cache_root:      cache_dir.path().into(),
            commands:        Vec::new(),
            cache_retention: CacheRetentionLimit::Unlimited,
            status_cache:    Arc::new(Mutex::new(HashMap::new())),
            pause_state:     Arc::new(PauseState::default()),
            catch_up:        Arc::new(Mutex::new(HashSet::new())),
            timing:          LintTiming::for_test(),
        };
        reconcile_workers(
            &mut workers,
            desired,
            &config,
            WorkerStart::RunNow,
            &background_tx,
        );

        assert_eq!(workers.len(), 1);
        for (_, worker) in workers.drain() {
            stop_worker(worker);
        }
    }

    fn dummy_worker() -> (ProjectWorker, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let exited = Arc::new(AtomicBool::new(false));
        let exited_flag = Arc::clone(&exited);
        let (trigger_tx, trigger_rx) = mpsc::channel::<DispatchedTrigger>();
        let handle = thread::spawn(move || {
            drop(trigger_rx);
            while !stop_flag.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(10));
            }
            exited_flag.store(true, Ordering::Relaxed);
        });
        (
            ProjectWorker {
                stop,
                trigger_tx,
                child: Arc::new(Mutex::new(LintChildOwnership::Idle)),
                handle,
            },
            exited,
        )
    }
}
