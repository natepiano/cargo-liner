mod command;
mod handle;
mod request;
mod run_lock;
mod run_origin;
mod supervisor;

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::process::Child;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver as StdReceiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender as StdSender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Local;
use command::RunAttempt;
use command::RunCommandsConfig;
use command::publish_status;
use command::run_commands_for_project;
#[cfg(test)]
pub(super) use command::write_latest_under;
use handle::LintChildOwnership;
pub use handle::RuntimeHandle;
pub use handle::StartupLintRequestTime;
use handle::SupervisorMsg;
pub use request::RegisterProjectRequest;
pub use request::project_is_eligible;
pub(super) use run_lock::is_held as run_lock_is_held;
pub use run_origin::LintRunOrigin;
#[cfg(test)]
use supervisor::WorkerStart;
use supervisor::project_still_runnable;
pub use supervisor::spawn;

use super::artifacts;
use super::artifacts::LatestLintRecord;
use super::cache_size_index;
use super::cached_status::CachedLintStatus;
use super::command::LintCommand;
use super::command::LintCommandStatus;
use super::constants::DEFER_EXIT_CODE;
use super::constants::DEFER_RETRY;
use super::constants::DELETE_LINT_DEBOUNCE;
use super::constants::FILE_LOCK_WAIT_MARKER;
use super::constants::LINT_DEBOUNCE;
use super::constants::STOP_POLL;
use super::history;
use super::paths;
use super::run::LintRun;
use super::run::LintRunStatus;
use super::status;
use super::status::LintRunPhase;
use super::status::LintStatus;
use super::trigger::LintEventKind;
use super::trigger::LintTriggerEvent;
use super::trigger::LintTriggerKind;
use crate::channel::Sender;
use crate::config::CargoPortConfig;
use crate::config::DiscoveryLint;
use crate::config::LintCommandConfig;
use crate::config::LintConfig;
use crate::constants::CARGO_TOML;
use crate::project;
use crate::project::AbsolutePath;
use crate::scan::BackgroundMsg;

type ChildSlot = Arc<Mutex<LintChildOwnership>>;

/// Shared pause state read by every lint worker.
///
/// The global flag stops all workers. The set holds workspace or package roots
/// paused independently of that global switch.
#[derive(Default)]
struct PauseState {
    globally_paused: AtomicBool,
    paused_projects: Mutex<HashSet<AbsolutePath>>,
    #[cfg(test)]
    worker_starts:   Mutex<HashMap<AbsolutePath, WorkerStart>>,
    #[cfg(test)]
    worker_started:  Condvar,
}

impl PauseState {
    fn pause_all(&self) { self.globally_paused.store(true, Ordering::Relaxed); }

    fn resume_all(&self) { self.globally_paused.store(false, Ordering::Relaxed); }

    fn is_globally_paused(&self) -> bool { self.globally_paused.load(Ordering::Relaxed) }

    fn pause_project(&self, project_root: &AbsolutePath) {
        if let Ok(mut paused_projects) = self.paused_projects.lock() {
            paused_projects.insert(project_root.clone());
        }
    }

    fn resume_project(&self, project_root: &AbsolutePath) {
        if let Ok(mut paused_projects) = self.paused_projects.lock() {
            paused_projects.remove(project_root);
        }
    }

    fn is_project_paused(&self, project_root: &AbsolutePath) -> bool {
        self.is_globally_paused()
            || self
                .paused_projects
                .lock()
                .is_ok_and(|paused_projects| paused_projects.contains(project_root))
    }
}
