use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use crate::lint;
use crate::lint::PersistedLintPause;
use crate::project::AbsolutePath;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LintPause {
    Active,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectPause {
    Active,
    Paused,
}

/// Each lint worker reads `PauseState` before it runs lint.
/// `globally_paused` stops all workers.
/// `paused_projects` tracks workspace or package roots independently of `globally_paused`.
#[derive(Default)]
pub(super) struct PauseState {
    globally_paused: AtomicBool,
    paused_projects: Mutex<HashSet<AbsolutePath>>,
}

impl PauseState {
    pub(super) fn pause_all(&self) { self.globally_paused.store(true, Ordering::Relaxed); }

    pub(super) fn resume_all(&self) { self.globally_paused.store(false, Ordering::Relaxed); }

    pub(super) fn global_pause(&self) -> LintPause {
        if self.globally_paused.load(Ordering::Relaxed) {
            LintPause::Paused
        } else {
            LintPause::Active
        }
    }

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

    pub(super) fn project_pause(&self, project_root: &AbsolutePath) -> ProjectPause {
        if self.global_pause() == LintPause::Paused {
            return ProjectPause::Paused;
        }
        match self.paused_projects.lock() {
            Ok(projects) if projects.contains(project_root) => ProjectPause::Paused,
            Ok(_) | Err(_) => ProjectPause::Active,
        }
    }
}

/// Refresh the in-memory project pause set from the markers belonging to the
/// projects a runtime now owns. A runtime swap starts with an empty set, so
/// this restores individual pauses before any new worker can run lint.
pub(super) fn sync_persisted_project_pauses<'a>(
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
pub(super) fn sync_persisted_project_pause(
    pause_state: &PauseState,
    cache_root: &Path,
    project_root: &AbsolutePath,
) {
    match lint::persisted_project_pause_under(cache_root, project_root.as_path()) {
        PersistedLintPause::Paused => pause_state.pause_project(project_root),
        PersistedLintPause::Resumed => pause_state.resume_project(project_root),
    }
}
