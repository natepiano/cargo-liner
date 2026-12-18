use super::App;
use super::PendingClean;
use crate::project::AbsolutePath;

/// An action waiting for user confirmation (y/n).
pub(crate) enum ConfirmAction {
    /// `cargo clean` on the project at this absolute path.
    Clean(AbsolutePath),
    /// `cargo clean` fanned out across every checkout in a worktree
    /// group (primary + every linked worktree). Triggered by the
    /// Clean shortcut when a `VisibleRow::Root` over a
    /// `WorktreeGroup` is selected.
    CleanGroup {
        primary: AbsolutePath,
        linked:  Vec<AbsolutePath>,
    },
    /// Pause lint operations for one workspace or standalone package. A
    /// workspace member always resolves to this owning lint root.
    PauseLintProject(AbsolutePath),
    /// Pause all lint operations: kill in-flight runs and hold new runs until
    /// the user toggles back. Resuming needs no confirmation.
    PauseAllLints,
}

impl ConfirmAction {
    pub(in crate::tui) fn execute(self, app: &mut App) {
        match self {
            Self::Clean(abs_path) => {
                if app.start_clean(&abs_path) {
                    app.inflight
                        .pending_cleans_mut()
                        .push_back(PendingClean { abs_path });
                }
            },
            Self::CleanGroup { primary, linked } => {
                // Call `start_clean` for each checkout in order.
                // It shows "Already clean" for a missing target directory.
                // Queue only the paths that need a clean, as for a single project.
                for path in std::iter::once(primary).chain(linked) {
                    if app.start_clean(&path) {
                        app.inflight
                            .pending_cleans_mut()
                            .push_back(PendingClean { abs_path: path });
                    }
                }
            },
            Self::PauseLintProject(project_root) => {
                app.pause_project_lints(&project_root);
            },
            Self::PauseAllLints => app.pause_all_lints(),
        }
    }
}

/// The [`crate::tui::app::App`]-owned confirmation lifecycle.
///
/// [`ConfirmationModalState::Open`] keeps its non-cloneable [`ConfirmAction`]
/// together with the [`ConfirmationReadiness`] that determines whether
/// accepting it may execute that action.
pub(crate) enum ConfirmationModalState {
    /// No confirmation is currently consuming input.
    Closed,
    /// One action is visible and owns the matching readiness state.
    Open {
        action:    ConfirmAction,
        readiness: ConfirmationReadiness,
    },
}

impl ConfirmationModalState {
    pub(crate) const fn is_open(&self) -> bool { matches!(self, Self::Open { .. }) }
}

/// Whether the action in an open [`ConfirmationModalState`] may execute.
pub(crate) enum ConfirmationReadiness {
    /// The action can execute when the user accepts it.
    Ready,
    /// A clean action must wait for the metadata refresh for this primary
    /// workspace path before it may execute.
    VerifyingCleanMetadata(AbsolutePath),
}

impl ConfirmationReadiness {
    pub(crate) const fn is_verifying(&self) -> bool {
        matches!(self, Self::VerifyingCleanMetadata(_))
    }
}

/// Result of accepting the current [`ConfirmationModalState`] with `y`.
pub(crate) enum ConfirmationAcceptance {
    /// No confirmation was open, so normal input dispatch continues.
    Closed,
    /// The open action remains blocked on clean metadata verification.
    Verifying,
    /// The ready action was removed from its modal and may execute.
    Ready(ConfirmAction),
}
