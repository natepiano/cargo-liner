use std::time::SystemTime;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Local;

use super::AbsolutePath;
use super::Arc;
use super::Child;
#[cfg(test)]
use super::JoinHandle;
use super::LintEventKind;
use super::LintTriggerEvent;
use super::LintTriggerKind;
use super::Mutex;
use super::PauseState;
use super::RegisterProjectRequest;
use super::StdSender;

#[derive(Clone, Copy)]
pub enum StartupLintRequestTime {
    AtRequest,
    SourceChangedAt(SystemTime),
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
    pub(super) fn now(event: LintTriggerEvent) -> Self {
        Self {
            event,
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

    pub fn is_globally_paused(&self) -> bool { self.pause_state.is_globally_paused() }

    pub fn is_project_paused(&self, project_root: &AbsolutePath) -> bool {
        self.pause_state.is_project_paused(project_root)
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

pub struct SpawnResult {
    pub handle:            Option<RuntimeHandle>,
    pub warning:           Option<String>,
    #[cfg(test)]
    pub(crate) supervisor: Option<JoinHandle<()>>,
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

pub(super) enum LintChildOwnership {
    Idle,
    Running(Child),
}

pub(super) type ChildSlot = Arc<Mutex<LintChildOwnership>>;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "Tests must panic when the worker start signal fails."
)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::RuntimeHandle;
    use super::SpawnResult;
    use crate::channel::Sender;
    use crate::config::CargoPortConfig;
    use crate::lint::runtime::supervisor;
    use crate::lint::runtime::supervisor::LintTiming;
    use crate::lint::runtime::supervisor::WorkerStart;
    use crate::scan::BackgroundMsg;

    impl RuntimeHandle {
        /// Spawn a runtime whose workers debounce and poll on `LintTiming::for_test`.
        pub(crate) fn spawn_for_test(
            cargo_port_config: &CargoPortConfig,
            background_tx: Sender<BackgroundMsg>,
        ) -> SpawnResult {
            supervisor::spawn_with_timing(cargo_port_config, background_tx, LintTiming::for_test())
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
}
