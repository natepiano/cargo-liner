//! The `Ci` subsystem.
//!
//! Owns the CI field cluster: `fetch_tracker` (paths with
//! in-flight fetches), `fetch_toast` (the fire-once
//! "Retrieving CI runs" toast slot), and `display_modes`
//! (per-project `BranchOnly` vs `All`).
//!
//! `package_display` returns a typed [`CiDisplay`] enum for the
//! Ci row in the Package detail pane. `PackageData.ci_display` keeps this typed value.
//! The renderer in `tui/panes/package/pane.rs` matches the variants
//! of `CiDisplay` and `LintDisplay` to produce the display text.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use ratatui::Frame;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use tui_pane::Hittable;
use tui_pane::PaneFrameChrome;
use tui_pane::RenderFocus;
use tui_pane::Renderable;
use tui_pane::ToastTaskId;
use tui_pane::Viewport;

#[cfg(test)]
use crate::ci::CiRun;
use crate::ci::CiStatus;
use crate::project::AbsolutePath;
use crate::project::CheckoutInfo;
use crate::project::GithubRunCount;
use crate::project::HeadBranch;
use crate::project::HeadState;
use crate::project::ProjectCiInfo;
use crate::project::ProjectCiInfoAccess;
use crate::project::RepoInfo;
use crate::project::ResolvedBranch;
use crate::project::TrackedRef;
use crate::tui::app::CiRunDisplayMode;
use crate::tui::hit_test::HoverTarget;
use crate::tui::panes;
use crate::tui::panes::CiData;
use crate::tui::panes::CiTablePlan;
use crate::tui::panes::PaneId;
use crate::tui::render_context::PaneRenderCtx;

/// Whether a repo branch lookup has arrived at the pane boundary.
#[derive(Clone, Copy)]
pub(in crate::tui) enum RepoBranchProbe<'a> {
    Awaiting,
    Probed(&'a ResolvedBranch),
}

/// Whether checkout metadata has reached a CI decision.
#[derive(Clone, Copy)]
pub(in crate::tui) enum CheckoutProbe<'a> {
    Awaiting,
    Probed(&'a CheckoutInfo),
}

/// Whether the parent repository's CI runs describe this checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum CiApplicability {
    Applies,
    Unpublished,
    UnreadableEvidence,
}

impl CiApplicability {
    pub(in crate::tui) fn of(
        checkout: CheckoutProbe<'_>,
        default_branch: RepoBranchProbe<'_>,
    ) -> Self {
        let CheckoutProbe::Probed(checkout) = checkout else {
            return Self::Applies;
        };
        match &checkout.head {
            HeadState::Detached { .. } | HeadState::Unborn => Self::Applies,
            HeadState::Unreadable => Self::UnreadableEvidence,
            HeadState::Branch(name) => match (&checkout.primary_tracked_ref, default_branch) {
                (
                    TrackedRef::Unreadable,
                    RepoBranchProbe::Awaiting | RepoBranchProbe::Probed(_),
                )
                | (
                    TrackedRef::Named(_) | TrackedRef::Untracked,
                    RepoBranchProbe::Probed(ResolvedBranch::Unreadable),
                ) => Self::UnreadableEvidence,
                (
                    TrackedRef::Named(_),
                    RepoBranchProbe::Awaiting
                    | RepoBranchProbe::Probed(ResolvedBranch::Named(_) | ResolvedBranch::NotFound),
                ) => Self::Applies,
                (
                    TrackedRef::Untracked,
                    RepoBranchProbe::Probed(ResolvedBranch::Named(default)),
                ) if name == default => Self::Applies,
                (
                    TrackedRef::Untracked,
                    RepoBranchProbe::Awaiting
                    | RepoBranchProbe::Probed(ResolvedBranch::Named(_) | ResolvedBranch::NotFound),
                ) => Self::Unpublished,
            },
        }
    }
}

/// CI applicability, local runs, and the GitHub count for the Package pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) enum CiDisplay {
    #[default]
    NoWorkflow,
    UnpublishedBranch,
    NoRuns,
    Unreadable,
    Runs {
        ci_status:    Option<CiStatus>,
        local:        usize,
        github_total: GithubRunCount,
    },
}

/// The `Ci` subsystem owns three fields:
///
/// - `fetch_tracker` (`HashSet<AbsolutePath>`-backed [`CiFetchTracker`]) — paths with an in-flight
///   CI fetch. Bespoke type rather than `RunningTracker<K>`: no toast slot, no started-at
///   timestamp.
/// - `fetch_toast` (`Option<ToastTaskId>`) — fire-once toast slot consumed via `take_fetch_toast`
///   at fetch completion. Different lifecycle from `Lint::running` / `Github::running` (which are
///   sticky-during-flight), so it's a plain field rather than wrapped in `RunningTracker`.
/// - `display_modes` (`HashMap<AbsolutePath, CiRunDisplayMode>`) — per-project `BranchOnly` vs
///   `All` selection. Treated as domain state (which CI runs are surfaced for this project), not UI
///   state.
pub(in crate::tui) struct Ci {
    pub fetch_tracker: CiFetchTracker,
    fetch_toast:       Option<ToastTaskId>,
    display_modes:     HashMap<AbsolutePath, CiRunDisplayMode>,
    /// Per-pane cursor for the CI runs pane.
    pub viewport:      Viewport,
    /// Per-pane focus snapshot stamped before the render loop.
    pub focus:         RenderFocus,
    /// Cached CI table content built per-frame in
    /// `panes::build_ci_data`.
    content:           Option<CiData>,
    /// Table plan for `content`, built at render and kept while the
    /// content and the pane width hold.
    table_plan:        Option<CiTablePlan>,
}

impl Ci {
    pub(in crate::tui) fn new() -> Self {
        Self {
            fetch_tracker: CiFetchTracker::default(),
            fetch_toast:   None,
            display_modes: HashMap::new(),
            viewport:      Viewport::new(),
            focus:         RenderFocus::inactive(),
            content:       None,
            table_plan:    None,
        }
    }

    // `Ci::viewport` stores the pane viewport.

    // `content`, `set_content` and `clear_content` access cached `CiData`.

    pub(in crate::tui) const fn content(&self) -> Option<&CiData> { self.content.as_ref() }

    /// Store new CI data. Equal data keeps the stored table plan.
    pub(in crate::tui) fn set_content(&mut self, data: CiData) {
        if self.content.as_ref() == Some(&data) {
            return;
        }
        self.content = Some(data);
        self.table_plan = None;
    }

    pub(in crate::tui) fn clear_content(&mut self) {
        self.content = None;
        self.table_plan = None;
    }

    /// The content, the table plan slot and the viewport, borrowed apart for
    /// the pane render.
    pub(in crate::tui) const fn render_parts(
        &mut self,
    ) -> (Option<&CiData>, &mut Option<CiTablePlan>, &mut Viewport) {
        (
            self.content.as_ref(),
            &mut self.table_plan,
            &mut self.viewport,
        )
    }

    #[cfg(test)]
    pub fn override_runs_for_test(&mut self, runs: Vec<CiRun>) {
        if let Some(ci) = self.content.as_mut() {
            ci.runs = runs;
            ci.mode_label = None;
        }
        self.table_plan = None;
    }

    // `Ci::fetch_tracker` tracks paths with in-flight CI requests.

    // `set_fetch_toast` and `take_fetch_toast` manage the fire-once toast slot.

    pub(in crate::tui) const fn set_fetch_toast(&mut self, task_id: Option<ToastTaskId>) {
        self.fetch_toast = task_id;
    }

    pub(in crate::tui) const fn take_fetch_toast(&mut self) -> Option<ToastTaskId> {
        self.fetch_toast.take()
    }

    // `display_mode_for`, `set_display_mode` and `clear_display_modes` manage per-path
    // `CiRunDisplayMode`.

    pub(in crate::tui) fn display_mode_for(&self, path: &Path) -> CiRunDisplayMode {
        self.display_modes.get(path).copied().unwrap_or_default()
    }

    pub(in crate::tui) fn display_mode_label_for(&self, path: &Path) -> &'static str {
        match self.display_mode_for(path) {
            CiRunDisplayMode::BranchOnly => "branch",
            CiRunDisplayMode::All => "all",
        }
    }

    pub(in crate::tui) fn set_display_mode(&mut self, path: AbsolutePath, mode: CiRunDisplayMode) {
        self.display_modes.insert(path, mode);
    }

    pub(in crate::tui) fn remove_display_mode(&mut self, path: &Path) {
        self.display_modes.remove(path);
    }

    pub(in crate::tui) fn clear_display_modes(&mut self) { self.display_modes.clear(); }
}

/// Render-time CI snapshot.
///
/// Owns a copy of every [`Ci`] field that the per-row CI status
/// lookup needs. Built by [`Ci::status_lookup`] before the render
/// loop runs; consumed by
/// [`crate::tui::project_list_state::ProjectList::ci_status_using_lookup`].
///
/// Owning the data (instead of borrowing `&Ci`) is what lets the
/// render dispatch loop hand the CI pane's own `&mut Ci` to its
/// `Renderable::render` impl in the same pass — the lookup carries
/// what other panes (mainly `ProjectListPane`) need to read.
pub(in crate::tui) struct CiStatusLookup {
    display_modes: HashMap<PathBuf, CiRunDisplayMode>,
}

impl CiStatusLookup {
    /// Per-path display mode (`BranchOnly` / `All`), or the default
    /// when the path has no explicit override.
    pub(in crate::tui) fn display_mode_for(&self, path: &Path) -> CiRunDisplayMode {
        self.display_modes.get(path).copied().unwrap_or_default()
    }
}

impl Ci {
    /// Take a render-time snapshot of the per-project display-mode
    /// map.
    ///
    /// The returned [`CiStatusLookup`] owns its data, so the render
    /// loop can read CI status (via
    /// [`crate::tui::project_list_state::ProjectList::ci_status_using_lookup`])
    /// without holding a `&Ci` — which is what frees the CI pane's
    /// own dispatcher to hold `&mut self.ci` at the same time.
    #[must_use]
    pub(in crate::tui) fn status_lookup(&self) -> CiStatusLookup {
        CiStatusLookup {
            display_modes: self
                .display_modes
                .iter()
                .map(|(path, mode)| (path.as_path().to_path_buf(), *mode))
                .collect(),
        }
    }

    /// Build the [`CiDisplay`] for the CI row in the Package detail pane
    /// for the selected project or worktree group.
    ///
    /// In `panes/pane_data/detail_data.rs`, `build_pane_data_common` calls
    /// `compute_package_displays` with the result of `compute_ci_status`.
    /// `compute_package_displays` supplies the project data to `Ci::package_display`.
    /// This method reads the display mode from `self` without querying the project tree.
    ///
    /// - `ProjectList::repo_info_for` supplies `repo_info`. All checkouts in a group share the
    ///   repository's workflows and default branch.
    /// - `ProjectList::git_info_for` supplies `git_info`. `CiApplicability::of` uses the primary
    ///   checkout's branch, its upstream and the default branch to detect unpublished branches.
    /// - `ProjectList::ci_info_for` supplies `ci_info` for the primary path.
    ///   `Ci::filtered_run_count` counts local runs for the display mode. `ci_info` also supplies
    ///   `github_total`. `Ci::package_display` does not add run counts across checkouts.
    /// - `latest_conclusion` via `ProjectList::ci_status_using_lookup` for single-project rows and
    ///   `ProjectList::ci_status_for_root_item_using_lookup` for worktree groups. The group lookup
    ///   checks all worktree paths. Any failure gives `Failed`. It returns `Passed` if at least one
    ///   path has a status and all available statuses are `Passed`. Otherwise, it returns `None`.
    ///   Only `latest_conclusion` combines data from the group. The primary checkout supplies all
    ///   other data.
    /// - `Ci::package_display` accepts `is_worktree_group` to match `Lint::package_display` and
    ///   support future text for groups. It ignores the flag because `latest_conclusion` already
    ///   includes the group result.
    #[allow(
        clippy::too_many_arguments,
        reason = "wide CI dependency surface (Q6 in docs/app-api.md)"
    )]
    pub(in crate::tui) fn package_display(
        &self,
        abs: &AbsolutePath,
        repo_info: Option<&RepoInfo>,
        git_info: Option<&CheckoutInfo>,
        ci_info: ProjectCiInfoAccess<'_>,
        latest_conclusion: Option<CiStatus>,
        is_worktree_group: bool,
    ) -> CiDisplay {
        let _ = is_worktree_group;
        let has_workflows = repo_info.is_some_and(|r| r.workflows.is_present());
        if !has_workflows {
            return CiDisplay::NoWorkflow;
        }
        let checkout = git_info.map_or(CheckoutProbe::Awaiting, CheckoutProbe::Probed);
        let default_branch = repo_info.map_or(RepoBranchProbe::Awaiting, |repo| {
            RepoBranchProbe::Probed(&repo.default_branch)
        });
        match CiApplicability::of(checkout, default_branch) {
            CiApplicability::UnreadableEvidence => return CiDisplay::Unreadable,
            CiApplicability::Unpublished => return CiDisplay::UnpublishedBranch,
            CiApplicability::Applies => {},
        }
        let display_mode = self.display_mode_for(abs.as_path());
        let (local, github_total) = match ci_info {
            ProjectCiInfoAccess::Unfetched => (0, GithubRunCount::Loading),
            ProjectCiInfoAccess::Loaded(info) => (
                Self::filtered_run_count(info, git_info, display_mode),
                info.github_total,
            ),
        };
        if local == 0 && matches!(github_total, GithubRunCount::Known(0)) {
            return CiDisplay::NoRuns;
        }
        CiDisplay::Runs {
            ci_status: latest_conclusion,
            local,
            github_total,
        }
    }

    /// Count `info.runs` after applying the display-mode
    /// filter. `BranchOnly` keeps only runs matching the
    /// current branch (when available); `All` keeps every
    /// run. Mirrors the filtering in
    /// `ProjectList::ci_runs_for_ci_pane`.
    fn filtered_run_count(
        info: &ProjectCiInfo,
        git_info: Option<&CheckoutInfo>,
        display_mode: CiRunDisplayMode,
    ) -> usize {
        let Some(HeadBranch::Named(branch)) = git_info.map(|checkout| checkout.head.branch_name())
        else {
            return info.runs.len();
        };
        if matches!(display_mode, CiRunDisplayMode::All) {
            return info.runs.len();
        }
        info.runs.iter().filter(|run| run.branch == branch).count()
    }
}

/// Runtime-only CI fetch tracking. Persistent CI data lives on the project
/// hierarchy; this only records which owner paths currently have a request
/// in flight.
#[derive(Default)]
pub(in crate::tui) struct CiFetchTracker {
    inner: HashSet<AbsolutePath>,
}

/// `CiFetchTracker::complete` distinguishes a removed request from an untracked path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum CiFetchCompletion {
    Completed,
    Untracked,
}

impl CiFetchTracker {
    pub(in crate::tui) fn start(&mut self, path: AbsolutePath) { self.inner.insert(path); }

    pub(in crate::tui) fn complete(&mut self, path: &Path) -> CiFetchCompletion {
        if self.inner.remove(path) {
            CiFetchCompletion::Completed
        } else {
            CiFetchCompletion::Untracked
        }
    }

    pub(in crate::tui) fn is_fetching(&self, path: &Path) -> bool { self.inner.contains(path) }

    pub(in crate::tui) fn clear(&mut self) { self.inner.clear(); }

    pub(in crate::tui) fn retain(&mut self, mut keep: impl FnMut(&AbsolutePath) -> bool) {
        self.inner.retain(|path| keep(path));
    }
}

impl Renderable<PaneRenderCtx<'_>> for Ci {
    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        ctx: &PaneRenderCtx<'_>,
    ) -> Option<PaneFrameChrome> {
        Some(panes::render_ci_pane_body(frame, area, self, ctx))
    }
}

impl Hittable<HoverTarget> for Ci {
    fn hit_test_at(&self, pos: Position) -> Option<HoverTarget> {
        let row = panes::hit_test_table_row(&self.viewport, pos)?;
        Some(HoverTarget::PaneRow {
            pane: PaneId::CiRuns,
            row,
        })
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::project::RepositoryProbe;

    fn assert_ci_count_rows(
        buffer: &Buffer,
        area: Rect,
        width: u16,
        expected: &str,
    ) -> anyhow::Result<()> {
        use anyhow::Context;

        use crate::tui::test_support;

        if expected == "No CI runs" {
            assert!(
                test_support::find_text_cell(buffer, area, expected).is_some(),
                "{width}: {:?}",
                test_support::rows(buffer)
            );
        } else {
            let local =
                test_support::find_text_cell(buffer, area, "local 0").context("Local CI count")?;
            let github =
                test_support::find_text_cell(buffer, area, expected).context("GitHub CI count")?;
            assert_eq!(
                github,
                (local.0, local.1 + 1),
                "{width}: {:?}",
                test_support::rows(buffer)
            );
        }
        Ok(())
    }

    #[test]
    fn ci_messages_keep_known_counts_after_failure_and_older_pages() -> anyhow::Result<()> {
        use anyhow::Context;
        use tui_pane::ColorMode;

        use crate::project::GithubRunCount;
        use crate::project::RepoInfo;
        use crate::project::WorkflowPresence;
        use crate::scan::BackgroundMsg;
        use crate::scan::CiFetchResult;
        use crate::tui::panes::CiFetchKind;
        use crate::tui::panes::PaneId;
        use crate::tui::terminal::CiFetchMsg;
        use crate::tui::test_support;

        let scratch = tempfile::tempdir()?;
        let path = AbsolutePath::from(scratch.path());
        for width in [80, 95] {
            let item = test_support::make_package("alpha", path.as_path());
            let mut app = test_support::make_app_with_color_mode(&[item], ColorMode::Colored);
            let entry = app
                .project_list
                .entry_containing_mut(path.as_path())
                .context("Project entry")?;
            entry.git_repo.associate().repo_info = RepositoryProbe::Repository(RepoInfo {
                workflows: WorkflowPresence::Present,
                ..RepoInfo::default()
            });
            app.scan.bump_generation();
            app.ensure_detail_cached();
            let loading = test_support::draw_ui(&mut app, width)?;
            let area = app.panes.tiled_layout.area(PaneId::Package);
            assert!(
                test_support::find_text_cell(&loading, area, "gh …").is_some(),
                "{width}: {:?}",
                test_support::rows(&loading)
            );

            for (count, expected) in [
                (GithubRunCount::Unavailable, "gh ?"),
                (GithubRunCount::Known(0), "No CI runs"),
                (GithubRunCount::Unavailable, "No CI runs"),
                (GithubRunCount::Known(2104), "gh 2104"),
                (GithubRunCount::Unavailable, "gh 2104"),
            ] {
                app.background
                    .background_sender()
                    .send(BackgroundMsg::CiRuns {
                        path:         path.clone(),
                        runs:         Vec::new(),
                        github_total: count,
                    })?;
                app.poll_background();
                app.ensure_detail_cached();
                let buffer = test_support::draw_ui(&mut app, width)?;
                let area = app.panes.tiled_layout.area(PaneId::Package);
                assert_ci_count_rows(&buffer, area, width, expected)?;
            }
            for (result, kind) in [
                (
                    CiFetchResult::Loaded {
                        runs:         Vec::new(),
                        github_total: 2,
                    },
                    CiFetchKind::Older,
                ),
                (CiFetchResult::CacheOnly(Vec::new()), CiFetchKind::Sync),
            ] {
                app.background
                    .ci_fetch_sender()
                    .send(CiFetchMsg::Complete {
                        path: path.to_string(),
                        result,
                        kind,
                    })?;
                app.poll_background();
                app.ensure_detail_cached();
                let buffer = test_support::draw_ui(&mut app, width)?;
                let area = app.panes.tiled_layout.area(PaneId::Package);
                assert!(
                    test_support::find_text_cell(&buffer, area, "gh 2104").is_some(),
                    "{width}: {:?}",
                    test_support::rows(&buffer)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn no_workflow_when_repo_info_missing() {
        let ci = Ci::new();
        let abs = AbsolutePath::from(std::path::Path::new("/abs/x"));
        let display = ci.package_display(
            &abs,
            None,
            None,
            ProjectCiInfoAccess::Unfetched,
            None,
            false,
        );
        assert_eq!(display, CiDisplay::NoWorkflow);
    }

    #[test]
    fn default_is_no_workflow() {
        assert_eq!(CiDisplay::default(), CiDisplay::NoWorkflow);
    }
}
