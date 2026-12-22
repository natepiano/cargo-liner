use std::time::SystemTime;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Local;

use super::AbsolutePath;
use super::LintTriggerEvent;
use super::RegisterProjectRequest;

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
