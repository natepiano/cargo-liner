#[cfg(test)]
use std::collections::HashMap;
use std::collections::HashSet;
#[cfg(test)]
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

#[cfg(test)]
use super::supervisor::WorkerStart;
use crate::project::AbsolutePath;

/// Each lint worker reads `PauseState` before it runs lint.
/// `globally_paused` stops all workers.
/// `paused_projects` tracks workspace or package roots independently of `globally_paused`.
#[derive(Default)]
pub(super) struct PauseState {
    globally_paused:           AtomicBool,
    paused_projects:           Mutex<HashSet<AbsolutePath>>,
    #[cfg(test)]
    pub(super) worker_starts:  Mutex<HashMap<AbsolutePath, WorkerStart>>,
    #[cfg(test)]
    pub(super) worker_started: Condvar,
}

impl PauseState {
    pub(super) fn pause_all(&self) { self.globally_paused.store(true, Ordering::Relaxed); }

    pub(super) fn resume_all(&self) { self.globally_paused.store(false, Ordering::Relaxed); }

    pub(super) fn is_globally_paused(&self) -> bool { self.globally_paused.load(Ordering::Relaxed) }

    pub(super) fn replace_persisted_pauses(&self, persisted_pauses: HashSet<AbsolutePath>) {
        if let Ok(mut paused_projects) = self.paused_projects.lock() {
            *paused_projects = persisted_pauses;
        }
    }

    pub(super) fn pause_project(&self, project_root: &AbsolutePath) {
        if let Ok(mut paused_projects) = self.paused_projects.lock() {
            paused_projects.insert(project_root.clone());
        }
    }

    pub(super) fn resume_project(&self, project_root: &AbsolutePath) {
        if let Ok(mut paused_projects) = self.paused_projects.lock() {
            paused_projects.remove(project_root);
        }
    }

    pub(super) fn is_project_paused(&self, project_root: &AbsolutePath) -> bool {
        self.is_globally_paused()
            || self
                .paused_projects
                .lock()
                .is_ok_and(|paused_projects| paused_projects.contains(project_root))
    }
}
