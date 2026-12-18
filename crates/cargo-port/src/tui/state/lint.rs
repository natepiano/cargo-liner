//! The `Lint` subsystem.
//!
//! Owns the lint runtime, in-flight paths, the running-toast slot,
//! and the on-disk cache stat counter. Startup-pass trackers live on
//! the `Startup` subsystem.
//!
//! The four lookup functions (`status_for_path`, `status_for_root`,
//! `status_for_worktree`, `run_count_at`) return unframed
//! `LintStatus` — callers apply `animation_elapsed` to
//! `status.icon()` at render time.
//!
//! `package_display` returns a typed [`LintDisplay`] enum for the
//! Lint row in the Package detail pane. The renderer matches on
//! variants directly, so `PackageData.lint_display` carries
//! `LintDisplay` rather than a pre-rendered string.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Alignment;
use ratatui::layout::Constraint;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::text::Text;
use ratatui::widgets::Cell;
use ratatui::widgets::Row;
use ratatui::widgets::Table;
use tui_pane::ACTIVITY_SPINNER;
use tui_pane::ColorMode;
use tui_pane::Hittable;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneTitleCount;
use tui_pane::RenderFocus;
use tui_pane::Renderable;
use tui_pane::RunningTracker;
use tui_pane::ToastId;
use tui_pane::ToastTaskId;
use tui_pane::TrackedItem;
use tui_pane::TrackedItemActivity;
use tui_pane::Viewport;
use tui_pane::error_color;
use tui_pane::label_color;
use tui_pane::render_viewport_table;
use tui_pane::success_color;
use tui_pane::title_color;
use tui_pane::warning_color;

use super::Config;
use super::constants::CATCH_UP_LINT_TOAST_TITLE;
use super::constants::NORMAL_LINT_TOAST_TITLE;
use crate::config::LintIndicator;
use crate::constants::LINT_NO_LOG;
use crate::lint::ArchiveSizeLookup;
use crate::lint::CacheUsage;
use crate::lint::LintRun;
use crate::lint::LintRunDuration;
use crate::lint::LintRunFinishTime;
use crate::lint::LintRunOrigin;
use crate::lint::LintRunPhase;
use crate::lint::LintRunStatus;
use crate::lint::LintStatus;
use crate::lint::LintStatusKind;
use crate::lint::RuntimeHandle;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::RootItem;
use crate::project::Visibility;
use crate::tui::columns::LintCell;
use crate::tui::hit_test::HoverTarget;
use crate::tui::integration;
use crate::tui::panes;
use crate::tui::panes::LintsData;
use crate::tui::panes::PaneId;
use crate::tui::panes::lint_constants;
use crate::tui::project_list_state::ProjectList;
use crate::tui::render;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::theme_roles;

/// Display value for the Lint row in the Package detail pane.
///
/// Pattern: typed display values, not pre-rendered strings (see
/// "Recurring patterns" in `docs/app-api.md`). The Package
/// renderer matches on variants and applies `animation_elapsed`
/// to `status.icon()` at render time.
///
/// - `NotRust` — selected project is not a Rust project; no cargo lint applies.
/// - `NoRuns` — Rust project, but no lint history (zero runs).
/// - `Runs { count, status }` — Rust project with at least one lint run. `status` is unframed; the
///   renderer frames the icon at render time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) enum LintDisplay {
    /// Default for partial / placeholder `PackageData` (e.g.,
    /// submodules and other non-Rust contexts where the Lint row
    /// is excluded by `package_fields_from_data` anyway).
    #[default]
    NotRust,
    NoRuns,
    Runs {
        count:  usize,
        status: LintStatus,
    },
}

#[derive(Clone, Copy)]
enum LintRowLayout {
    Stacked,
    Compact,
    Wide,
}

impl LintRowLayout {
    const fn for_width(width: u16) -> Self {
        if width < lint_constants::COMPACT_TABLE_MIN_WIDTH {
            Self::Stacked
        } else if width < lint_constants::WIDE_TABLE_MIN_WIDTH {
            Self::Compact
        } else {
            Self::Wide
        }
    }

    fn row_height(self, height: u16) -> u16 {
        match self {
            Self::Stacked => height.min(lint_constants::STACKED_RUN_HEIGHT),
            Self::Compact | Self::Wide => 1,
        }
    }
}

struct LintRowsCtx<'a> {
    animation_elapsed: Duration,
    viewport:          &'a Viewport,
    draw_window:       Range<usize>,
    pane_focus_state:  PaneFocusState,
    color_mode:        ColorMode,
    layout:            LintRowLayout,
    row_height:        u16,
}

/// The `Lint` subsystem. Owns the lint runtime, in-flight
/// paths, running-toast slot, and the disk cache stat counter.
pub(in crate::tui) struct Lint {
    /// Tokio runtime handle that runs cargo lint commands. Spawned
    /// at startup; replaced by [`Self::set_runtime`] when lint
    /// config (`lint.enabled`, `lint.parallel`, `lint.cache_root`)
    /// changes. `None` when lint is disabled.
    runtime:          Option<RuntimeHandle>,
    /// Presentation-only state for the sticky normal "N lints running" toast.
    /// This tracker is updated only from live `LintStatus` messages whose
    /// origin is [`LintRunOrigin::Normal`].
    running:          RunningTracker<AbsolutePath>,
    /// Presentation-only state for the sticky startup catch-up lint toast.
    /// Keeping this as a separate slot makes it impossible for a later normal
    /// lint to append to the catch-up toast.
    catch_up_running: RunningTracker<AbsolutePath>,
    /// The sticky "Lints paused" warning toast's id while lint is paused;
    /// `None` when running. Paused state is exactly "we hold this toast", so
    /// the toast cannot get out of sync with whether lint is paused.
    pause_toast:      Option<ToastId>,
    /// Bytes used by the on-disk lint-log cache (`~/.cache/cargo-port/lints/`).
    /// Refreshed by `App::refresh_lint_cache_usage_from_disk`,
    /// displayed in the Settings popup.
    pub cache_usage:  CacheUsage,
    /// Per-pane cursor for the Lints pane.
    pub viewport:     Viewport,
    /// Per-pane focus snapshot stamped before the render loop.
    pub focus:        RenderFocus,
    /// Cached Lints table content built per-frame in
    /// `panes::build_lints_data`.
    content:          Option<LintsData>,
    row_rects:        Vec<(Rect, usize)>,
}

impl Lint {
    /// Construct a fresh `Lint` carrying the runtime handle. The
    /// handle is initialized once at app startup; subsequent
    /// config-driven respawns flow through [`Self::set_runtime`].
    pub(in crate::tui) fn new(runtime: Option<RuntimeHandle>) -> Self {
        Self {
            runtime,
            running: RunningTracker::new(),
            catch_up_running: RunningTracker::new(),
            pause_toast: None,
            cache_usage: CacheUsage::default(),
            viewport: Viewport::new(),
            focus: RenderFocus::inactive(),
            content: None,
            row_rects: Vec::new(),
        }
    }

    // `Lint::viewport` stores the Lints pane viewport.

    // `content`, `set_content` and `clear_content` manage cached `LintsData`.

    pub(in crate::tui) const fn content(&self) -> Option<&LintsData> { self.content.as_ref() }

    pub(in crate::tui) fn set_content(&mut self, data: LintsData) { self.content = Some(data); }

    pub(in crate::tui) fn clear_content(&mut self) { self.content = None; }

    /// The content, the viewport and the row hit rects, borrowed apart for
    /// the pane render.
    pub(in crate::tui) const fn render_parts(
        &mut self,
    ) -> (Option<&LintsData>, &mut Viewport, &mut Vec<(Rect, usize)>) {
        (
            self.content.as_ref(),
            &mut self.viewport,
            &mut self.row_rects,
        )
    }

    // `runtime`, `runtime_clone` and `set_runtime` expose or replace the lint `RuntimeHandle`.

    /// The lint runtime handle, if lint is enabled.
    pub(in crate::tui) const fn runtime(&self) -> Option<&RuntimeHandle> { self.runtime.as_ref() }

    /// Clone the runtime handle. Used by spawn paths that want an
    /// owned handle (e.g., [`crate::tui::app::App::reload_lint_history`]).
    pub(in crate::tui) fn runtime_clone(&self) -> Option<RuntimeHandle> { self.runtime.clone() }

    /// Replace the runtime handle. Called by the config-reload
    /// path when lint settings change.
    pub(in crate::tui) fn set_runtime(&mut self, handle: Option<RuntimeHandle>) {
        self.runtime = handle;
    }

    // `pause_toast` records paused state for `is_paused`, `set_pause_toast` and `take_pause_toast`.

    /// Whether lint is paused. Paused exactly when the sticky warning toast
    /// is held.
    pub(in crate::tui) const fn is_paused(&self) -> bool { self.pause_toast.is_some() }

    /// Record the sticky "paused" warning toast and enter the paused state.
    pub(in crate::tui) const fn set_pause_toast(&mut self, id: ToastId) {
        self.pause_toast = Some(id);
    }

    /// Leave the paused state, returning the sticky toast id to dismiss.
    pub(in crate::tui) const fn take_pause_toast(&mut self) -> Option<ToastId> {
        self.pause_toast.take()
    }

    // `apply_lint_status` and the origin-aware tracker helpers project live status into running
    // toasts.

    pub(in crate::tui) fn apply_lint_status(
        &mut self,
        path: AbsolutePath,
        kind: LintStatusKind,
        origin: LintRunOrigin,
    ) {
        match kind {
            LintStatusKind::Running(phase) => {
                self.remove_from_other_running_toast(origin, path.as_path());
                self.running_tracker_mut(origin).mark_running(
                    path,
                    Instant::now(),
                    activity_for(phase),
                );
            },
            LintStatusKind::Passed
            | LintStatusKind::Failed
            | LintStatusKind::EnvUnavailable
            | LintStatusKind::Stale
            | LintStatusKind::Waiting
            | LintStatusKind::NoLog => self.clear_running_path(path.as_path()),
        }
    }

    pub(in crate::tui) fn clear_running_path(&mut self, path: &Path) {
        self.running.remove(path);
        self.catch_up_running.remove(path);
    }

    pub(in crate::tui) fn toast_items_for_origin(
        &self,
        origin: LintRunOrigin,
    ) -> (Option<ToastTaskId>, Vec<TrackedItem>) {
        self.running_tracker(origin).items_for_toast(
            |p| project::home_relative_path(p.as_path()),
            integration::path_key,
        )
    }

    pub(in crate::tui) const fn running_toast_title(origin: LintRunOrigin) -> &'static str {
        match origin {
            LintRunOrigin::CatchUp => CATCH_UP_LINT_TOAST_TITLE,
            LintRunOrigin::Normal => NORMAL_LINT_TOAST_TITLE,
        }
    }

    pub(in crate::tui) const fn set_running_toast_for_origin(
        &mut self,
        origin: LintRunOrigin,
        toast: Option<ToastTaskId>,
    ) {
        match origin {
            LintRunOrigin::CatchUp => self.catch_up_running.toast = toast,
            LintRunOrigin::Normal => self.running.toast = toast,
        }
    }

    #[cfg(test)]
    pub fn running_toast_is_empty(&self) -> bool {
        self.running.is_empty() && self.catch_up_running.is_empty()
    }

    #[cfg(test)]
    pub const fn running_toast_id(&self) -> Option<ToastTaskId> { self.running.toast }

    pub(in crate::tui) fn running_toast_path_count(&self) -> usize {
        self.running.running.len() + self.catch_up_running.running.len()
    }

    #[cfg(test)]
    pub fn running_toast_contains_path(&self, path: &Path) -> bool {
        self.running.running.contains_key(path) || self.catch_up_running.running.contains_key(path)
    }

    #[cfg(test)]
    pub fn normal_running_toast_contains_path(&self, path: &Path) -> bool {
        self.running.running.contains_key(path)
    }

    #[cfg(test)]
    pub fn catch_up_running_toast_contains_path(&self, path: &Path) -> bool {
        self.catch_up_running.running.contains_key(path)
    }

    const fn running_tracker(&self, origin: LintRunOrigin) -> &RunningTracker<AbsolutePath> {
        match origin {
            LintRunOrigin::CatchUp => &self.catch_up_running,
            LintRunOrigin::Normal => &self.running,
        }
    }

    const fn running_tracker_mut(
        &mut self,
        origin: LintRunOrigin,
    ) -> &mut RunningTracker<AbsolutePath> {
        match origin {
            LintRunOrigin::CatchUp => &mut self.catch_up_running,
            LintRunOrigin::Normal => &mut self.running,
        }
    }

    fn remove_from_other_running_toast(&mut self, origin: LintRunOrigin, path: &Path) {
        match origin {
            LintRunOrigin::CatchUp => {
                self.running.remove(path);
            },
            LintRunOrigin::Normal => {
                self.catch_up_running.remove(path);
            },
        }
    }

    // `set_cache_usage` replaces `Lint::cache_usage`.

    pub(in crate::tui) const fn set_cache_usage(&mut self, usage: CacheUsage) {
        self.cache_usage = usage;
    }

    // `status_for_path`, `status_for_root`, `status_for_worktree` and `run_count_at` read project
    // lint state.

    /// Lint status of the project at `path`. Returns
    /// [`LintStatus::NoLog`] when the path has no lint history.
    pub(in crate::tui) fn status_for_path(projects: &ProjectList, path: &Path) -> LintStatus {
        projects
            .lint_at_path(path)
            .map_or(LintStatus::NoLog, |lr| lr.status().clone())
    }

    /// Lint status of a `RootItem` (single project or worktree
    /// group), aggregated across the group's checkouts when
    /// applicable. Delegates to [`RootItem::lint_rollup_status`].
    pub(in crate::tui) fn status_for_root(item: &RootItem) -> LintStatus {
        item.lint_rollup_status()
    }

    /// Lint status of a single worktree entry within a worktree
    /// group; `worktree_index` 0 is the primary checkout.
    pub(in crate::tui) fn status_for_worktree(
        item: &RootItem,
        worktree_index: usize,
    ) -> LintStatus {
        match item {
            RootItem::Worktrees(group) => group.lint_status_for_worktree(worktree_index),
            _ => LintStatus::NoLog,
        }
    }

    /// Run count at `path`, or 0 when no lint history exists.
    pub(in crate::tui) fn run_count_at(projects: &ProjectList, path: &Path) -> usize {
        projects.lint_at_path(path).map_or(0, |lr| lr.runs().len())
    }

    /// Build the [`LintDisplay`] for the Package detail pane row
    /// at the selected project.
    ///
    /// `is_worktree_group` is true when the selected row's
    /// package title is "Worktree Group" — i.e., the detail
    /// pane is showing a worktree-group rollup. In that case the
    /// status aggregates across the group's checkouts and the run
    /// count sums across them. Otherwise the lookup is per-path.
    pub(in crate::tui) fn package_display(
        projects: &ProjectList,
        abs: &AbsolutePath,
        is_worktree_group: bool,
        is_rust: bool,
    ) -> LintDisplay {
        if !is_rust {
            return LintDisplay::NotRust;
        }
        let path = abs.as_path();
        let (status, count) = if is_worktree_group {
            let group_item = projects.iter().find(|entry| {
                entry.root_item.path() == abs && matches!(&entry.root_item, RootItem::Worktrees(_))
            });
            match group_item.map(|entry| &entry.root_item) {
                Some(item @ RootItem::Worktrees(group)) => {
                    let status = Self::status_for_root(item);
                    let count: usize = group
                        .iter_entries()
                        .filter(|entry| entry.visibility() == Visibility::Visible)
                        .map(|entry| Self::run_count_at(projects, entry.path().as_path()))
                        .sum();
                    (status, count)
                },
                _ => (
                    Self::status_for_path(projects, path),
                    Self::run_count_at(projects, path),
                ),
            }
        } else {
            (
                Self::status_for_path(projects, path),
                Self::run_count_at(projects, path),
            )
        };
        // When `count == 0` for a first in-progress or deferred run, keep `LintDisplay::Runs` so
        // the detail pane shows its spinner or waiting icon, matching the project-list column and
        // toast that use `status` directly. The renderer omits the zero count.
        if count == 0 && !matches!(status, LintStatus::Running(..) | LintStatus::Waiting) {
            LintDisplay::NoRuns
        } else {
            LintDisplay::Runs { count, status }
        }
    }
}

/// The toast-framework activity a lint run's phase projects to. A run stopped
/// on a cargo file lock is making no progress, so its spinner reads as stalled.
const fn activity_for(phase: LintRunPhase) -> TrackedItemActivity {
    match phase {
        LintRunPhase::Executing => TrackedItemActivity::Progressing,
        LintRunPhase::Blocked => TrackedItemActivity::Stalled,
    }
}

/// The color a live lint spinner takes. Blocked on a cargo file lock reads as
/// an error color so a stuck run is visible at a glance; anything else spins
/// in the accent color.
pub(in crate::tui) fn running_spinner_color(phase: LintRunPhase) -> Color {
    match phase {
        LintRunPhase::Executing => tui_pane::accent_color(),
        LintRunPhase::Blocked => tui_pane::error_color(),
    }
}

/// Resolve a [`LintStatus`] to the [`LintCell`] (icon + style
/// pair) rendered in the Lint column. Free fn so renderers can
/// call it from `Pane::render` with typed refs (no `&App`).
pub(in crate::tui) fn lint_cell_for(
    status: &LintStatus,
    config: &Config,
    animation_elapsed: Duration,
) -> LintCell {
    if config.lint_enabled() == LintIndicator::Disabled {
        return LintCell::from_parts(LINT_NO_LOG, ratatui::style::Style::default());
    }
    let icon = integration::lint_icon_for(status.kind()).frame_at(animation_elapsed);
    let style = match status {
        LintStatus::Running(_, phase) => {
            ratatui::style::Style::default().fg(running_spinner_color(*phase))
        },
        LintStatus::EnvUnavailable(_) => {
            ratatui::style::Style::default().fg(tui_pane::warning_color())
        },
        LintStatus::Passed(_)
        | LintStatus::Failed(_)
        | LintStatus::Stale
        | LintStatus::Waiting
        | LintStatus::NoLog => ratatui::style::Style::default(),
    };
    LintCell::from_parts(icon, style)
}

impl Renderable<PaneRenderCtx<'_>> for Lint {
    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        ctx: &PaneRenderCtx<'_>,
    ) -> Option<PaneFrameChrome> {
        Some(render_lints_pane_body(frame, area, self, ctx))
    }
}

impl Hittable<HoverTarget> for Lint {
    fn hit_test_at(&self, pos: Position) -> Option<HoverTarget> {
        let row = self
            .row_rects
            .iter()
            .find_map(|(area, row)| area.contains(pos).then_some(*row))?;
        Some(HoverTarget::PaneRow {
            pane: PaneId::Lints,
            row,
        })
    }
}

#[cfg(test)]
thread_local! {
    /// Counts the lint rows built with content, one per drawn run.
    static LINT_ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn lints_panel_title(data: &LintsData, focused: bool, cursor: usize) -> String {
    if data.runs.is_empty() {
        let msg = if data.project_kind.is_rust() {
            "No lint runs"
        } else {
            "No lint runs — not a Rust project"
        };
        return format!(" {msg} ");
    }
    tui_pane::pane_title(
        "Lint Runs",
        &PaneTitleCount::Single {
            len:    data.runs.len(),
            cursor: focused.then_some(cursor),
        },
    )
}

/// The frame for a pane with no lint runs to list.
///
/// Reported unfocused whatever the pane's own focus is, which is the
/// dim shade `empty_pane_block` drew before the frame was shared.
fn empty_lints_chrome(title: &str) -> PaneFrameChrome {
    PaneFrameChrome {
        title: title.to_string(),
        focused: false,
        ..PaneFrameChrome::default()
    }
}

/// The lint rows built with content on this thread since the last call.
#[cfg(test)]
fn take_lint_rows_built() -> usize { LINT_ROWS_BUILT.with(|built| built.replace(0)) }

fn build_lint_rows(
    runs: &[LintRun],
    sizes: &[ArchiveSizeLookup],
    phases: &[LintRunPhase],
    ctx: &LintRowsCtx<'_>,
) -> Vec<Row<'static>> {
    let date_style = Style::default()
        .fg(title_color())
        .add_modifier(Modifier::BOLD);

    // Rows outside the draw window are empty: the table never draws them.
    let placeholder = Row::default().height(ctx.row_height);
    let window = ctx.draw_window.clone();
    let mut rows = Vec::with_capacity(runs.len());
    rows.extend(std::iter::repeat_n(placeholder.clone(), window.start));
    // The date shows only where it changes, so the row above the window seeds it.
    let mut current_date = window
        .start
        .checked_sub(1)
        .and_then(|above| runs.get(above))
        .map_or_default(|run| panes::format_date(&run.started_at));

    for (row_index, lint_run) in window.clone().zip(&runs[window.clone()]) {
        #[cfg(test)]
        LINT_ROWS_BUILT.with(|built| built.set(built.get() + 1));
        let date = panes::format_date(&lint_run.started_at);
        let date_cell = if date == current_date {
            Cell::from("")
        } else {
            current_date.clone_from(&date);
            Cell::from(Span::styled(date.clone(), date_style))
        };

        let start_time = panes::format_time(&lint_run.started_at);
        let end_time = match &lint_run.finished_at {
            LintRunFinishTime::NotRecorded => "—".to_string(),
            LintRunFinishTime::Recorded(time) => panes::format_time(time),
        };
        let duration = match lint_run.duration_ms {
            LintRunDuration::NotRecorded => panes::format_duration(None),
            LintRunDuration::MeasuredMilliseconds(ms) => panes::format_duration(Some(ms)),
        };
        let size = match sizes.get(row_index) {
            Some(ArchiveSizeLookup::KnownBytes(bytes)) => render::format_bytes(*bytes),
            Some(ArchiveSizeLookup::UnknownRun) | None => "—".to_string(),
        };

        let (result, row_style) = lint_result(
            lint_run,
            phases
                .get(row_index)
                .copied()
                .unwrap_or(LintRunPhase::Executing),
            ctx.animation_elapsed,
        );
        let pane_selection_state =
            tui_pane::selection_state(ctx.viewport, row_index, ctx.pane_focus_state);
        if matches!(ctx.layout, LintRowLayout::Stacked) {
            rows.push(
                Row::new(vec![
                    Cell::from(Text::from(vec![
                        Line::from("Date"),
                        Line::styled(date, date_style),
                        Line::from("Duration"),
                        Line::from(duration),
                    ])),
                    Cell::from(format!("Start\n{start_time}\nSize\n{size}")),
                    Cell::from(format!("End\n{end_time}\nResult\n{result}")),
                ])
                .height(ctx.row_height)
                .style(pane_selection_state.patch(row_style, ctx.color_mode)),
            );
            continue;
        }
        rows.push(
            Row::new(vec![
                date_cell,
                Cell::from(
                    Line::from(Span::styled(start_time, Style::default().fg(label_color())))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(end_time, Style::default().fg(label_color())))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(duration, Style::default().fg(label_color())))
                        .alignment(Alignment::Right),
                ),
                Cell::from(
                    Line::from(Span::styled(size, Style::default().fg(label_color())))
                        .alignment(Alignment::Right),
                ),
                Cell::from(result),
            ])
            .style(pane_selection_state.patch(row_style, ctx.color_mode)),
        );
    }
    rows.extend(std::iter::repeat_n(placeholder, runs.len() - window.end));

    rows
}

fn lint_result(
    run: &LintRun,
    phase: LintRunPhase,
    animation_elapsed: Duration,
) -> (&'static str, Style) {
    match run.status {
        LintRunStatus::Running => {
            let spinner = running_lint_spinner(animation_elapsed);

            (spinner, Style::default().fg(running_spinner_color(phase)))
        },
        LintRunStatus::Passed => ("passed", Style::default().fg(success_color())),
        LintRunStatus::Failed => ("failed", Style::default().fg(error_color())),
        // `LintRunStatus::EnvUnavailable` renders "no env" instead of "failed": direnv could
        // not build the environment, so no lint command examined the code.
        LintRunStatus::EnvUnavailable => ("no env", Style::default().fg(warning_color())),
    }
}

fn running_lint_spinner(animation_elapsed: Duration) -> &'static str {
    ACTIVITY_SPINNER.frame_at(animation_elapsed)
}

/// Body of `LintsPane::render`. Same as
/// `cpu::render_cpu_pane_body`: typed parameters instead of
/// `&mut App`. Helpers above already operate on `&Viewport`.
fn render_lints_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut Lint,
    pane_render_ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = pane_render_ctx.color_mode;
    let focused = pane.focus.is_focused();
    let pane_focus_state = pane.focus.pane_focus_state;
    let (content, viewport, row_rects_slot) = pane.render_parts();
    let Some(lints_data) = content else {
        return empty_lints_chrome(" No Lint Runs ");
    };

    let title = lints_panel_title(lints_data, focused, viewport.pos());
    let mut pane_frame_chrome = PaneFrameChrome {
        title,
        focused: focused && !lints_data.runs.is_empty(),
        ..PaneFrameChrome::default()
    };

    let inner = tui_pane::frame_inner(area);
    let table_inner = Rect {
        x: inner.x.saturating_add(lint_constants::TABLE_LEFT_MARGIN),
        width: inner
            .width
            .saturating_sub(lint_constants::TABLE_LEFT_MARGIN),
        ..inner
    };
    let layout = LintRowLayout::for_width(table_inner.width);
    let row_height = layout.row_height(inner.height);
    viewport.set_content_area(inner);
    viewport.set_viewport_rows(usize::from(if matches!(layout, LintRowLayout::Stacked) {
        inner.height.checked_div(row_height).unwrap_or(0)
    } else {
        inner.height.saturating_sub(1)
    }));

    let run_count = lints_data.runs.len();
    viewport.set_len(run_count);
    if run_count == 0 {
        row_rects_slot.clear();
        return pane_frame_chrome;
    }

    let header_height = u16::from(!matches!(layout, LintRowLayout::Stacked));
    let table_area = Rect {
        height: (header_height
            + u16::try_from(viewport.visible_rows())
                .unwrap_or(u16::MAX)
                .saturating_mul(row_height))
        .min(inner.height),
        ..table_inner
    };
    let draw_window = panes::table_draw_window(
        run_count,
        viewport.scroll_offset(),
        viewport.pos(),
        row_height,
        table_area.height,
    );
    let rows = build_lint_rows(
        &lints_data.runs,
        &lints_data.sizes,
        &lints_data.phases,
        &LintRowsCtx {
            animation_elapsed: pane_render_ctx.animation_elapsed,
            viewport,
            draw_window,
            pane_focus_state,
            color_mode: mode,
            layout,
            row_height,
        },
    );

    let table = lint_table(rows, layout);

    render_viewport_table(frame, table, table_area, viewport);
    let row_rects = lint_row_rects(
        inner,
        header_height,
        row_height,
        viewport.scroll_offset()..run_count,
        viewport.visible_rows(),
    );
    // The selection bar reaches the left border across the margin cell.
    for (rect, row) in &row_rects {
        theme_roles::paint_selection(
            frame,
            Rect {
                width: lint_constants::TABLE_LEFT_MARGIN.min(rect.width),
                ..*rect
            },
            tui_pane::selection_state(viewport, *row, pane_focus_state),
            mode,
        );
    }
    *row_rects_slot = row_rects;
    pane_frame_chrome
        .labels
        .extend(tui_pane::overflow_affordance_label(
            area,
            viewport.overflow(),
            Style::default().fg(label_color()),
        ));

    pane_frame_chrome
}

/// Full-width hit rects for the visible runs, one per run.
fn lint_row_rects(
    inner: Rect,
    header_height: u16,
    row_height: u16,
    runs: Range<usize>,
    visible_rows: usize,
) -> Vec<(Rect, usize)> {
    runs.take(visible_rows)
        .enumerate()
        .map(|(slot, row)| {
            (
                Rect::new(
                    inner.x,
                    inner.y + header_height + u16::try_from(slot).unwrap_or(u16::MAX) * row_height,
                    inner.width,
                    row_height,
                ),
                row,
            )
        })
        .collect()
}

fn lint_table(rows: Vec<Row<'static>>, layout: LintRowLayout) -> Table<'static> {
    let col_header_style = Style::default()
        .fg(theme_roles::column_header_color())
        .add_modifier(Modifier::BOLD);

    let widths = if matches!(layout, LintRowLayout::Stacked) {
        vec![
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Min(8),
        ]
    } else if matches!(layout, LintRowLayout::Compact) {
        [10, 8, 8, 8, 9, 6]
            .into_iter()
            .map(Constraint::Length)
            .collect()
    } else {
        vec![
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(9),
            Constraint::Length(8),
        ]
    };
    let table = Table::new(rows, widths);
    let table = if matches!(layout, LintRowLayout::Stacked) {
        table
    } else {
        table.header(
            Row::new(vec![
                Cell::from("Date"),
                Cell::from(Line::from("Start").alignment(Alignment::Right)),
                Cell::from(Line::from("End").alignment(Alignment::Right)),
                Cell::from(Line::from("Duration").alignment(Alignment::Right)),
                Cell::from(Line::from("Size").alignment(Alignment::Right)),
                Cell::from("Result"),
            ])
            .style(col_header_style),
        )
    };
    table
        .column_spacing(if matches!(layout, LintRowLayout::Wide) {
            2
        } else {
            1
        })
        .row_highlight_style(Style::default())
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;
    use crate::tui::test_support;

    #[test]
    fn new_starts_with_no_runtime_and_empty_inflight() {
        let lint = Lint::new(None);
        assert!(lint.runtime().is_none());
        assert!(lint.running_toast_is_empty());
        assert!(lint.running_toast_id().is_none());
    }

    #[test]
    fn running_toast_round_trip() {
        let mut lint = Lint::new(None);
        lint.set_running_toast_for_origin(LintRunOrigin::Normal, Some(ToastTaskId(7)));
        assert_eq!(lint.running_toast_id(), Some(tui_pane::ToastTaskId(7)));
        lint.set_running_toast_for_origin(LintRunOrigin::Normal, None);
        assert!(lint.running_toast_id().is_none());
    }

    #[test]
    fn running_lint_toasts_are_separate_by_origin() {
        let mut lint = Lint::new(None);
        let path = AbsolutePath::from(Path::new("/abs/a"));

        lint.apply_lint_status(
            path.clone(),
            LintStatusKind::Running(LintRunPhase::Executing),
            LintRunOrigin::CatchUp,
        );
        assert!(lint.catch_up_running_toast_contains_path(path.as_path()));
        assert!(!lint.normal_running_toast_contains_path(path.as_path()));

        lint.apply_lint_status(
            path.clone(),
            LintStatusKind::Running(LintRunPhase::Executing),
            LintRunOrigin::Normal,
        );
        assert!(!lint.catch_up_running_toast_contains_path(path.as_path()));
        assert!(lint.normal_running_toast_contains_path(path.as_path()));

        lint.apply_lint_status(path.clone(), LintStatusKind::Passed, LintRunOrigin::Normal);
        assert!(!lint.running_toast_contains_path(path.as_path()));
    }

    #[test]
    fn a_blocked_run_turns_the_lint_spinner_red() {
        assert_eq!(
            running_spinner_color(LintRunPhase::Executing),
            tui_pane::accent_color()
        );
        assert_eq!(
            running_spinner_color(LintRunPhase::Blocked),
            tui_pane::error_color()
        );
    }

    #[test]
    fn a_blocked_run_stalls_its_toast_item() {
        let mut lint = Lint::new(None);
        let path = AbsolutePath::from(Path::new("/abs/a"));

        lint.apply_lint_status(
            path.clone(),
            LintStatusKind::Running(LintRunPhase::Blocked),
            LintRunOrigin::Normal,
        );
        let (_toast, items) = lint.toast_items_for_origin(LintRunOrigin::Normal);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].activity, TrackedItemActivity::Stalled);

        // `LintRunPhase::Executing` moves the same item back to `TrackedItemActivity::Progressing`
        // after lock acquisition without restarting the item.
        lint.apply_lint_status(
            path,
            LintStatusKind::Running(LintRunPhase::Executing),
            LintRunOrigin::Normal,
        );
        let (_toast, items) = lint.toast_items_for_origin(LintRunOrigin::Normal);
        assert_eq!(items[0].activity, TrackedItemActivity::Progressing);
    }

    #[test]
    fn package_display_returns_not_rust_when_is_rust_false() {
        let projects = ProjectList::default();
        let abs = AbsolutePath::from(Path::new("/abs/x"));
        assert_eq!(
            Lint::package_display(&projects, &abs, false, false),
            LintDisplay::NotRust,
        );
    }

    #[test]
    fn package_display_returns_no_runs_when_rust_with_zero_runs() {
        let projects = ProjectList::default();
        let abs = AbsolutePath::from(Path::new("/abs/x"));
        assert_eq!(
            Lint::package_display(&projects, &abs, false, true),
            LintDisplay::NoRuns,
        );
    }

    #[test]
    fn run_count_at_returns_zero_for_unknown_path() {
        let projects = ProjectList::default();
        assert_eq!(Lint::run_count_at(&projects, Path::new("/abs/missing")), 0);
    }

    #[test]
    fn status_for_path_returns_no_log_for_unknown_path() {
        let projects = ProjectList::default();
        assert_eq!(
            Lint::status_for_path(&projects, Path::new("/abs/missing")),
            LintStatus::NoLog,
        );
    }

    #[test]
    fn lint_runs_keep_whole_headers_dates_and_values_at_each_window_width() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.lint.set_content(LintsData {
            runs: vec![LintRun {
                run_id:        "recorded-run".to_string(),
                started_at:    "2026-10-31T19:00:55-04:00".to_string(),
                finished_at:   LintRunFinishTime::Recorded("2026-10-31T19:02:55-04:00".to_string()),
                duration_ms:   LintRunDuration::MeasuredMilliseconds(120_000),
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 1024,
            }],
            sizes: vec![ArchiveSizeLookup::KnownBytes(1024)],
            ..LintsData::default()
        });
        for mode in [ColorMode::Colored, ColorMode::NoColor] {
            app.framework.color_mode = mode;
            for width in [60, 80, 160] {
                let buffer = test_support::draw_ui(&mut app, width)?;
                let area = app.panes.tiled_layout.area(PaneId::Lints);
                for value in [
                    "Start",
                    "End",
                    "Duration",
                    "Size",
                    "Result",
                    "2026-10-31",
                    "19:00:55",
                    "19:02:55",
                    "passed",
                ] {
                    test_support::find_text_cell(&buffer, area, value).with_context(|| {
                        format!("width {width}, {value}: {:?}", test_support::rows(&buffer))
                    })?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn lint_draws_build_only_the_rows_the_table_shows() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.lint.set_content(LintsData {
            runs: (0..600)
                .map(|index| LintRun {
                    run_id:        format!("run-{index}"),
                    started_at:    format!(
                        "2026-10-{:02}T{:02}:{:02}:55-04:00",
                        if index < 300 { 31 } else { 30 },
                        index / 60 % 24,
                        index % 60
                    ),
                    finished_at:   LintRunFinishTime::NotRecorded,
                    duration_ms:   LintRunDuration::MeasuredMilliseconds(120_000),
                    status:        LintRunStatus::Passed,
                    commands:      Vec::new(),
                    archive_bytes: 1024,
                })
                .collect(),
            sizes: vec![ArchiveSizeLookup::KnownBytes(1024); 600],
            ..LintsData::default()
        });
        app.set_focus_to_pane(PaneId::Lints);
        app.lint.viewport.set_len(600);
        app.lint.viewport.set_pos(450);
        let _ = super::take_lint_rows_built();

        let buffer = test_support::draw_pane_at_size(&mut app, PaneId::Lints, 80, 20)?;

        let rows = test_support::rows(&buffer);
        test_support::position(&buffer, "07:30:55").context("selected run draws")?;
        // The top run continues the date of the run above it, so no date shows.
        assert!(
            !rows.iter().any(|row| row.contains("2026-10-30")),
            "{rows:?}"
        );
        let built = super::take_lint_rows_built();
        assert!(built <= 20, "{built} rows built for a 20-row pane");
        Ok(())
    }

    #[test]
    fn lint_runs_keep_one_cell_after_the_left_border_under_a_date_header() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.lint.set_content(LintsData {
            runs: vec![LintRun {
                run_id:        "recorded-run".to_string(),
                started_at:    "2026-10-31T19:00:55-04:00".to_string(),
                finished_at:   LintRunFinishTime::Recorded("2026-10-31T19:02:55-04:00".to_string()),
                duration_ms:   LintRunDuration::MeasuredMilliseconds(120_000),
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 1024,
            }],
            sizes: vec![ArchiveSizeLookup::KnownBytes(1024)],
            ..LintsData::default()
        });
        for mode in [ColorMode::Colored, ColorMode::NoColor] {
            app.framework.color_mode = mode;
            for width in [60, 80, 160] {
                let buffer = test_support::draw_ui(&mut app, width)?;
                let area = app.panes.tiled_layout.area(PaneId::Lints);
                let rows = test_support::rows(&buffer);
                for text in ["Date", "2026-10-31"] {
                    let (x, _) = test_support::find_text_cell(&buffer, area, text)
                        .with_context(|| format!("width {width}, {text}: {rows:?}"))?;
                    assert_eq!(x, area.x + 2, "width {width}, {text}: {rows:?}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn stacked_lint_runs_keep_whole_rows_and_matching_hits() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.lint.set_content(LintsData {
            runs: (0..6)
                .map(|index| LintRun {
                    run_id:        format!("run-{index}"),
                    started_at:    format!("2026-10-31T19:{index:02}:55-04:00"),
                    finished_at:   LintRunFinishTime::NotRecorded,
                    duration_ms:   LintRunDuration::MeasuredMilliseconds(120_000),
                    status:        LintRunStatus::Passed,
                    commands:      Vec::new(),
                    archive_bytes: 1024,
                })
                .collect(),
            sizes: vec![ArchiveSizeLookup::KnownBytes(1024); 6],
            ..LintsData::default()
        });
        app.set_focus_to_pane(PaneId::Lints);
        for mode in [ColorMode::Colored, ColorMode::NoColor] {
            app.framework.color_mode = mode;
            for (height, pages) in [(5, 6), (12, 3), (15, 2)] {
                for cursor in [0, 5] {
                    app.lint.viewport.set_len(6);
                    app.lint.viewport.set_pos(cursor);
                    let buffer =
                        test_support::draw_pane_at_size(&mut app, PaneId::Lints, 46, height)?;
                    let rows = test_support::rows(&buffer);
                    assert!(
                        rows.last()
                            .context("footer")?
                            .contains(&format!("of {pages}")),
                        "{rows:?}"
                    );
                    let selected = format!("19:{cursor:02}:55");
                    test_support::position(&buffer, &selected).context("selected run draws")?;
                    for (y, text) in rows
                        .iter()
                        .enumerate()
                        .take(usize::from(height - 1))
                        .skip(1)
                    {
                        let y = u16::try_from(y)?;
                        if text.contains("Date") {
                            let value = &rows[usize::from(y + 1)];
                            let index = (0..6)
                                .find(|index| value.contains(&format!("19:{index:02}:55")))
                                .context("run below its headers")?;
                            assert!(value.contains("2026-10-31"), "{rows:?}");
                            let visible = if height == 5 { 3 } else { 4 };
                            if visible == 4 {
                                assert!(rows[usize::from(y + 3)].contains("passed"), "{rows:?}");
                            }
                            for line in y..y + visible {
                                assert!(
                                    matches!(app.lint.hit_test_at(Position::new(2, line)), Some(HoverTarget::PaneRow { pane: PaneId::Lints, row }) if row == index)
                                );
                            }
                        } else if text.trim_matches(['│', '┃', ' ']).is_empty() {
                            assert!(app.lint.hit_test_at(Position::new(2, y)).is_none());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
