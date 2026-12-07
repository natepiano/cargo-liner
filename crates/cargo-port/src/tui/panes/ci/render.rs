use std::collections::HashSet;

use ratatui::Frame;
use ratatui::layout::Alignment;
use ratatui::layout::Constraint;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Cell;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Row;
use ratatui::widgets::Table;
use ratatui::widgets::TableState;
use tui_pane::ColorMode;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneSelectionState;
use tui_pane::PaneTitleCount;
use tui_pane::Viewport;
use tui_pane::label_color;
use unicode_width::UnicodeWidthStr;

use super::CiData;
use super::data::CiEmptyState;
use crate::ci;
use crate::ci::CiJob;
use crate::ci::CiJobTiming;
use crate::ci::CiRun;
use crate::ci::CiStatus;
use crate::constants::CI_DURATION_UNAVAILABLE;
use crate::tui::columns::ColumnSpec;
use crate::tui::columns::ColumnWidths;
use crate::tui::constants::CI_TIMESTAMP_WIDTH;
use crate::tui::panes::constants::CI_BRANCH_LONG_MIN_WIDTH;
use crate::tui::panes::constants::CI_BRANCH_MIN_WIDTH;
use crate::tui::panes::constants::CI_COMMIT_LONG_MIN_WIDTH;
use crate::tui::panes::constants::CI_COMMIT_MIN_WIDTH;
use crate::tui::panes::constants::CI_JOB_LABEL_MIN_WIDTH;
use crate::tui::panes::constants::CI_STATUS_GAP_WIDTH;
use crate::tui::panes::constants::OTHER_JOBS_HEADER;
use crate::tui::panes::pane_data;
use crate::tui::panes::support;
use crate::tui::render;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::state::Ci;
use crate::tui::theme_roles;

#[derive(Clone, Debug, PartialEq, Eq)]
enum CiDisplayColumn {
    Job(String),
    Other { jobs: Vec<String> },
}

impl CiDisplayColumn {
    fn header_min_label(&self) -> String {
        match self {
            Self::Job(name) => ci_header_label_for_width(name, CI_JOB_LABEL_MIN_WIDTH),
            Self::Other { .. } => OTHER_JOBS_HEADER.to_string(),
        }
    }

    fn header_label_for_width(&self, width: usize) -> String {
        match self {
            Self::Job(name) => ci_header_label_for_width(name, width),
            Self::Other { .. } => ci_header_label_for_width(OTHER_JOBS_HEADER, width),
        }
    }

    fn header_target_width(&self) -> usize {
        match self {
            Self::Job(name) => name.width(),
            Self::Other { .. } => OTHER_JOBS_HEADER.width(),
        }
    }
}

#[derive(Clone, Debug)]
struct CiJobColumn {
    name:          String,
    first_seen:    usize,
    max_runtime_s: u64,
}

#[cfg(test)]
thread_local! {
    /// Counts the CI column inferences, one per table layout pass.
    static COLUMN_INFERENCES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Counts the CI rows built with content, one per drawn run.
    static CI_ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The CI rows built with content on this thread since the last call.
#[cfg(test)]
pub(super) fn take_ci_rows_built() -> usize { CI_ROWS_BUILT.with(|built| built.replace(0)) }

/// The CI column inferences on this thread since the last call.
#[cfg(test)]
pub(super) fn take_column_inferences() -> usize {
    COLUMN_INFERENCES.with(|inferences| inferences.replace(0))
}

/// Job columns in first-seen order across `runs` (newest first), deduped by
/// exact job name and annotated with observed runtime for display planning.
fn infer_ci_columns(runs: &[CiRun]) -> Vec<CiJobColumn> {
    #[cfg(test)]
    COLUMN_INFERENCES.with(|inferences| inferences.set(inferences.get() + 1));
    let mut cols: Vec<CiJobColumn> = Vec::new();
    for run in runs {
        for job in &run.jobs {
            let runtime = job.timing.seconds().unwrap_or(0);
            if let Some(existing_ci_job_column) = cols.iter_mut().find(|col| col.name == job.name) {
                existing_ci_job_column.max_runtime_s =
                    existing_ci_job_column.max_runtime_s.max(runtime);
            } else {
                cols.push(CiJobColumn {
                    name:          job.name.clone(),
                    first_seen:    cols.len(),
                    max_runtime_s: runtime,
                });
            }
        }
    }
    cols
}

fn ci_job_display_columns(cols: &[CiJobColumn]) -> Vec<CiDisplayColumn> {
    cols.iter()
        .map(|col| CiDisplayColumn::Job(col.name.clone()))
        .collect()
}

fn ci_display_columns_for_width(runs: &[CiRun], inner_width: u16) -> Vec<CiDisplayColumn> {
    let cols = infer_ci_columns(runs);
    let all_ci_display_columns = ci_job_display_columns(&cols);
    if ci_table_fixed_width(runs, &all_ci_display_columns, CiDurations::Shown)
        <= usize::from(inner_width)
    {
        return all_ci_display_columns;
    }

    let mut ranked_ci_job_columns = cols.clone();
    ranked_ci_job_columns.sort_by(|left, right| {
        right
            .max_runtime_s
            .cmp(&left.max_runtime_s)
            .then_with(|| left.first_seen.cmp(&right.first_seen))
    });

    let mut selected = HashSet::new();
    for ci_job_column in ranked_ci_job_columns {
        selected.insert(ci_job_column.name.clone());
        let ci_display_columns = ci_grouped_display_columns(&cols, &selected);
        if ci_table_fixed_width(runs, &ci_display_columns, CiDurations::Shown)
            > usize::from(inner_width)
        {
            selected.remove(&ci_job_column.name);
        }
    }

    ci_grouped_display_columns(&cols, &selected)
}

fn ci_grouped_display_columns(
    cols: &[CiJobColumn],
    selected: &HashSet<String>,
) -> Vec<CiDisplayColumn> {
    let mut ci_display_columns = Vec::new();
    let mut other = Vec::new();
    for ci_job_column in cols {
        if selected.contains(&ci_job_column.name) {
            ci_display_columns.push(CiDisplayColumn::Job(ci_job_column.name.clone()));
        } else {
            other.push(ci_job_column.name.clone());
        }
    }
    if !other.is_empty() {
        ci_display_columns.push(CiDisplayColumn::Other { jobs: other });
    }
    ci_display_columns
}

fn build_ci_header_row(cols: &[CiDisplayColumn], widths: &[Constraint]) -> Row<'static> {
    let header_style = Style::default()
        .add_modifier(Modifier::BOLD)
        .fg(theme_roles::column_header_color());
    let mut header_cells = vec![
        Cell::from(" Commit").style(header_style),
        Cell::from("Branch").style(header_style),
        Cell::from("Timestamp").style(header_style),
    ];
    for (i, ci_display_column) in cols.iter().enumerate() {
        let width = constraint_width(widths.get(3 + i)).unwrap_or(CI_JOB_LABEL_MIN_WIDTH);
        header_cells.push(
            Cell::from(
                Line::from(ci_display_column.header_label_for_width(width))
                    .alignment(Alignment::Right),
            )
            .style(header_style),
        );
    }
    header_cells.push(ci_total_header_cell().style(header_style));
    Row::new(header_cells).bottom_margin(0)
}

fn build_ci_data_row(
    ci_run: &CiRun,
    cols: &[CiDisplayColumn],
    durations: CiDurations,
    commit_width: usize,
    branch_width: usize,
    pane_selection_state: PaneSelectionState,
    mode: ColorMode,
) -> Row<'static> {
    let timestamp = pane_data::format_timestamp(&ci_run.created_at);
    let total_dur = ci_total_seconds(ci_run).map_or_else(|| "—".to_string(), ci::format_secs);

    let commit = ci_run.commit_title.as_deref().unwrap_or("");
    let commit_style = Style::default();
    let mut cells = vec![
        Cell::from(ci_header_label_for_width(
            &format!(" {commit}"),
            commit_width,
        ))
        .style(commit_style),
        Cell::from(ci_header_label_for_width(&ci_run.branch, branch_width)),
        Cell::from(timestamp),
    ];

    for ci_display_column in cols {
        let data = ci_column_data(ci_run, ci_display_column);
        if let Some(data) = data {
            let style = render::ci_status_style(Some(data.status));
            cells.push(ci_metric_cell(
                data.duration.trim(),
                data.status,
                durations,
                style,
            ));
        } else {
            cells.push(ci_missing_metric_cell(durations));
        }
    }

    let total_style = render::ci_status_style(Some(ci_run.ci_status));
    cells.push(ci_metric_cell(
        total_dur.trim(),
        ci_run.ci_status,
        durations,
        total_style,
    ));

    Row::new(cells).style(pane_selection_state.overlay_style(mode))
}

fn ci_metric_cell(
    duration: &str,
    status: CiStatus,
    durations: CiDurations,
    style: Style,
) -> Cell<'static> {
    let mut spans = Vec::new();
    if durations == CiDurations::Shown {
        spans.push(Span::styled(duration.to_string(), style));
        spans.push(Span::styled(" ".repeat(CI_STATUS_GAP_WIDTH), style));
    }
    spans.push(Span::styled(
        render::ci_status_glyph(status).to_string(),
        style,
    ));
    Cell::from(Line::from(spans).alignment(Alignment::Right))
}

fn ci_missing_metric_cell(durations: CiDurations) -> Cell<'static> {
    let style = Style::default().fg(label_color());
    let label = if durations == CiDurations::Shown {
        format!(
            "—{}{}",
            " ".repeat(CI_STATUS_GAP_WIDTH),
            " ".repeat(ci_status_glyph_width())
        )
    } else {
        "—".to_string()
    };
    Cell::from(Line::from(Span::styled(label, style)).alignment(Alignment::Right))
}

struct CiColumnData {
    duration: String,
    status:   CiStatus,
}

fn ci_column_data(run: &CiRun, col: &CiDisplayColumn) -> Option<CiColumnData> {
    match col {
        CiDisplayColumn::Job(name) => {
            let job = run.jobs.iter().find(|job| &job.name == name)?;
            Some(CiColumnData {
                duration: ci_job_duration(&job.timing),
                status:   job.ci_status,
            })
        },
        CiDisplayColumn::Other { jobs } => ci_other_column_data(run, jobs),
    }
}

fn ci_job_duration(timing: &CiJobTiming) -> String {
    match timing {
        CiJobTiming::Measured(seconds) => ci::format_secs(*seconds),
        CiJobTiming::Unavailable => CI_DURATION_UNAVAILABLE.to_string(),
        CiJobTiming::CachedText(text) => text.clone(),
    }
}

fn ci_other_column_data(run: &CiRun, jobs: &[String]) -> Option<CiColumnData> {
    let other_jobs: Vec<&CiJob> = run
        .jobs
        .iter()
        .filter(|job| jobs.iter().any(|name| name == &job.name))
        .collect();
    if other_jobs.is_empty() {
        return None;
    }

    let duration_secs = other_jobs
        .iter()
        .try_fold(0_u64, |total, job| Some(total + job.timing.seconds()?));
    let duration =
        duration_secs.map_or_else(|| CI_DURATION_UNAVAILABLE.to_string(), ci::format_secs);

    Some(CiColumnData {
        duration,
        status: ci_jobs_status(&other_jobs),
    })
}

fn ci_jobs_status(jobs: &[&CiJob]) -> CiStatus {
    if jobs.iter().any(|job| job.ci_status.is_failure()) {
        return CiStatus::Failed;
    }
    if jobs.iter().any(|job| job.ci_status == CiStatus::Cancelled) {
        return CiStatus::Cancelled;
    }
    if jobs.iter().any(|job| job.ci_status.is_success()) {
        return CiStatus::Passed;
    }
    CiStatus::Skipped
}

fn build_ci_widths(
    ci_runs: &[CiRun],
    cols: &[CiDisplayColumn],
    durations: CiDurations,
    inner_width: u16,
) -> Vec<Constraint> {
    // `build_ci_widths` builds `ColumnSpec` entries for Commit, Branch, Timestamp, each
    // `CiDisplayColumn` and Total; `ci_metric_cell` combines duration and status glyph, so headers
    // can use both areas.
    let (commit_width, branch_width) = ci_description_widths(ci_runs, cols, durations, inner_width);
    let mut column_specs = vec![
        ColumnSpec {
            min: label_width(" Commit"),
            max: Some(commit_width),
        },
        ColumnSpec {
            min: branch_width,
            max: Some(branch_width),
        },
        ColumnSpec::fixed(CI_TIMESTAMP_WIDTH),
    ];
    for ci_display_column in cols {
        let label_min = label_width(&ci_display_column.header_min_label());
        if durations == CiDurations::Shown {
            column_specs.push(ColumnSpec::fit(label_min.max(ci_status_glyph_width_u16())));
        } else {
            column_specs.push(ColumnSpec::fixed(
                label_min.max(ci_status_glyph_width_u16()),
            ));
        }
    }
    let total_label = label_width("Total");
    if durations == CiDurations::Shown {
        column_specs.push(ColumnSpec::fit(
            total_label.max(ci_status_glyph_width_u16()),
        ));
    } else {
        column_specs.push(ColumnSpec::fixed(
            total_label.max(ci_status_glyph_width_u16()),
        ));
    }

    let spec_len = column_specs.len();
    let mut column_widths = ColumnWidths::new(column_specs);

    for run in ci_runs {
        column_widths.observe_cell_usize(0, run.commit_title.as_deref().unwrap_or("").width() + 1);
        column_widths.observe_cell_usize(1, run.branch.width());
    }
    if durations == CiDurations::Shown {
        for (i, ci_display_column) in cols.iter().enumerate() {
            let column_index = 3 + i;
            for run in ci_runs {
                if let Some(data) = ci_column_data(run, ci_display_column) {
                    column_widths.observe_cell_usize(
                        column_index,
                        ci_metric_content_width(data.duration.trim().width()),
                    );
                }
            }
        }
        let total_idx = 3 + cols.len();
        for run in ci_runs {
            if let Some(seconds) = ci_total_seconds(run) {
                column_widths.observe_cell_usize(
                    total_idx,
                    ci_metric_content_width(ci::format_secs(seconds).trim().width()),
                );
            }
        }
    }

    let mut resolved: Vec<u16> = (0..spec_len).map(|i| column_widths.get(i)).collect();
    let commit_floor = u16::try_from(ci_commit_min_width(ci_runs))
        .unwrap_or(u16::MAX)
        .max(label_width(" Commit"));
    widen_ci_header_columns(&mut resolved, cols, inner_width, commit_floor);
    if let Some(slack) = ci_width_slack(&resolved, inner_width) {
        let title_width = ci_runs
            .iter()
            .map(|run| run.commit_title.as_deref().unwrap_or("").width() + 1)
            .max()
            .unwrap_or(0);
        let grow_by = title_width
            .saturating_sub(usize::from(resolved[0]))
            .min(slack);
        resolved[0] = resolved[0].saturating_add(u16::try_from(grow_by).unwrap_or(u16::MAX));
    }
    let mut used = 0;
    resolved
        .into_iter()
        .enumerate()
        .take_while(|(index, width)| {
            used += usize::from(*width) + usize::from(*index > 0);
            used <= usize::from(inner_width)
        })
        .map(|(_, width)| Constraint::Length(width))
        .collect()
}

/// Display width of a header label, clamped to `u16`.
fn label_width(label: &str) -> u16 { u16::try_from(label.width()).unwrap_or(u16::MAX) }

fn ci_header_label_for_width(label: &str, width: usize) -> String {
    render::truncate_with_ellipsis(label, width, "\u{2026}")
}

/// Grows each job header toward its whole label. Free cells go first, then the
/// Commit column gives cells down to `commit_floor`.
fn widen_ci_header_columns(
    widths: &mut [u16],
    cols: &[CiDisplayColumn],
    inner_width: u16,
    commit_floor: u16,
) {
    let Some(slack) = ci_width_slack(widths, inner_width) else {
        return;
    };
    let mut spare = slack + usize::from(widths[0].saturating_sub(commit_floor));
    let mut grown = 0;

    for (i, ci_display_column) in cols.iter().enumerate() {
        if spare == 0 {
            break;
        }
        let idx = 3 + i;
        let target = ci_display_column.header_target_width();
        let current = usize::from(widths[idx]);
        let grow_by = target.saturating_sub(current).min(spare);
        widths[idx] = widths[idx].saturating_add(u16::try_from(grow_by).unwrap_or(u16::MAX));
        spare -= grow_by;
        grown += grow_by;
    }
    let from_commit = u16::try_from(grown.saturating_sub(slack)).unwrap_or(u16::MAX);
    widths[0] = widths[0].saturating_sub(from_commit);
}

fn ci_width_slack(widths: &[u16], inner_width: u16) -> Option<usize> {
    let used = widths
        .iter()
        .map(|width| usize::from(*width))
        .sum::<usize>()
        + widths.len().saturating_sub(1);
    usize::from(inner_width).checked_sub(used)
}

fn constraint_width(constraint: Option<&Constraint>) -> Option<usize> {
    match constraint {
        Some(Constraint::Length(width)) => Some(usize::from(*width)),
        _ => None,
    }
}

fn ci_duration_width(ci_runs: &[CiRun], col: &CiDisplayColumn, durations: CiDurations) -> usize {
    if durations == CiDurations::Shown {
        ci_metric_width(
            ci_duration_data_width(ci_runs, col),
            col.header_min_label().width(),
        )
    } else {
        col.header_min_label().width().max(ci_status_glyph_width())
    }
}

fn ci_duration_data_width(ci_runs: &[CiRun], col: &CiDisplayColumn) -> usize {
    ci_runs
        .iter()
        .filter_map(|run| ci_column_data(run, col))
        .map(|data| data.duration.trim().width())
        .max()
        .unwrap_or(0)
}

fn ci_metric_width(duration_width: usize, header_width: usize) -> usize {
    duration_width.max(header_width) + CI_STATUS_GAP_WIDTH + ci_status_glyph_width()
}

fn ci_metric_content_width(duration_width: usize) -> usize {
    duration_width + CI_STATUS_GAP_WIDTH + ci_status_glyph_width()
}

fn ci_status_glyph_width_u16() -> u16 { u16::try_from(ci_status_glyph_width()).unwrap_or(u16::MAX) }

fn ci_status_glyph_width() -> usize {
    [
        CiStatus::Passed,
        CiStatus::Failed,
        CiStatus::Cancelled,
        CiStatus::Skipped,
    ]
    .into_iter()
    .map(|status| render::ci_status_glyph(status).width())
    .max()
    .unwrap_or(0)
}

fn ci_description_widths(
    ci_runs: &[CiRun],
    cols: &[CiDisplayColumn],
    durations: CiDurations,
    inner_width: u16,
) -> (u16, u16) {
    let commit_min = ci_commit_min_width(ci_runs);
    let branch_min = ci_branch_min_width(ci_runs);
    let min_total = commit_min + branch_min;
    if min_total.saturating_add(1) > usize::from(inner_width) {
        let branch = ci_runs
            .iter()
            .map(|run| run.branch.width())
            .max()
            .unwrap_or(0)
            .max("Branch".width());
        if branch + CI_COMMIT_MIN_WIDTH < usize::from(inner_width) {
            let branch = u16::try_from(branch).unwrap_or(u16::MAX);
            return (inner_width.saturating_sub(branch + 1), branch);
        }
        return (inner_width, 0);
    }
    let available = usize::from(inner_width)
        .saturating_sub(ci_non_description_width(ci_runs, cols, durations))
        .max(min_total);

    let commit_observed = ci_runs
        .iter()
        .map(|run| run.commit_title.as_deref().unwrap_or("").width() + 1)
        .max()
        .unwrap_or(CI_COMMIT_MIN_WIDTH)
        .max(CI_COMMIT_MIN_WIDTH);
    let branch_observed = ci_runs
        .iter()
        .map(|run| run.branch.width())
        .max()
        .unwrap_or(CI_BRANCH_MIN_WIDTH)
        .max(CI_BRANCH_MIN_WIDTH);

    let branch_ceiling = (available / 3).max(branch_min);
    let branch = if branch_observed <= branch_ceiling
        && branch_observed <= available.saturating_sub(commit_min)
    {
        branch_observed
    } else {
        0
    };
    let commit = commit_observed
        .min(available.saturating_sub(branch))
        .max(commit_min);

    (
        u16::try_from(commit).unwrap_or(u16::MAX),
        u16::try_from(branch).unwrap_or(u16::MAX),
    )
}

fn ci_total_width(ci_runs: &[CiRun], durations: CiDurations) -> usize {
    if durations == CiDurations::Shown {
        ci_metric_width(ci_total_duration_width(ci_runs), "Total".width())
    } else {
        "Total".width().max(ci_status_glyph_width())
    }
}

fn ci_total_seconds(run: &CiRun) -> Option<u64> {
    if run.jobs.is_empty() {
        run.wall_clock_secs
    } else {
        run.jobs.iter().try_fold(0_u64, |total, job| {
            Some(total.saturating_add(job.timing.seconds()?))
        })
    }
}

fn ci_total_duration_width(ci_runs: &[CiRun]) -> usize {
    ci_runs
        .iter()
        .filter_map(ci_total_seconds)
        .map(|seconds| ci::format_secs(seconds).trim().width())
        .max()
        .unwrap_or(0)
}

fn ci_table_fixed_width(
    ci_runs: &[CiRun],
    cols: &[CiDisplayColumn],
    durations: CiDurations,
) -> usize {
    ci_description_min_width(ci_runs) + ci_non_description_width(ci_runs, cols, durations)
}

fn ci_description_min_width(ci_runs: &[CiRun]) -> usize {
    ci_commit_min_width(ci_runs) + ci_branch_min_width(ci_runs)
}

fn ci_commit_min_width(ci_runs: &[CiRun]) -> usize {
    let observed = ci_runs
        .iter()
        .map(|run| run.commit_title.as_deref().unwrap_or("").width() + 1)
        .max()
        .unwrap_or(CI_COMMIT_MIN_WIDTH);
    ci_content_aware_min_width(observed, CI_COMMIT_MIN_WIDTH, CI_COMMIT_LONG_MIN_WIDTH)
}

fn ci_branch_min_width(ci_runs: &[CiRun]) -> usize {
    let observed = ci_runs
        .iter()
        .map(|run| run.branch.width())
        .max()
        .unwrap_or(CI_BRANCH_MIN_WIDTH);
    ci_content_aware_min_width(observed, CI_BRANCH_MIN_WIDTH, CI_BRANCH_LONG_MIN_WIDTH)
}

const fn ci_content_aware_min_width(observed: usize, compact_min: usize, long_min: usize) -> usize {
    if observed > compact_min {
        if observed < long_min {
            observed
        } else {
            long_min
        }
    } else {
        compact_min
    }
}

fn ci_non_description_width(
    ci_runs: &[CiRun],
    cols: &[CiDisplayColumn],
    durations: CiDurations,
) -> usize {
    let column_count = 3 + cols.len() + 1;
    let base = usize::from(CI_TIMESTAMP_WIDTH);
    let job_columns: usize = cols
        .iter()
        .map(|ci_display_column| {
            ci_duration_width(ci_runs, ci_display_column, durations)
                .max(ci_display_column.header_target_width())
        })
        .sum();
    let total = ci_total_width(ci_runs, durations);
    base + job_columns + total + column_count.saturating_sub(1)
}

fn ci_display_table_durations(
    ci_runs: &[CiRun],
    cols: &[CiDisplayColumn],
    inner_width: u16,
) -> CiDurations {
    if ci_table_fixed_width(ci_runs, cols, CiDurations::Shown) <= usize::from(inner_width) {
        CiDurations::Shown
    } else {
        CiDurations::Hidden
    }
}

/// Whether the CI table shows job durations beside the status glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CiDurations {
    Shown,
    Hidden,
}

/// Select the cursor count shown in the CI title.
#[derive(Clone, Copy)]
enum CiTitleCursor {
    Hidden,
    Visible(usize),
}

fn ci_panel_title(data: &CiData, cursor: CiTitleCursor) -> String {
    let title = tui_pane::pane_title(
        "CI runs",
        &PaneTitleCount::Single {
            len:    data.runs.len(),
            cursor: match cursor {
                CiTitleCursor::Hidden => None,
                CiTitleCursor::Visible(position) => Some(position),
            },
        },
    );

    match (data.mode_label.as_deref(), data.current_branch.as_deref()) {
        (Some("branch"), Some(branch)) if !branch.is_empty() => {
            let base = title.trim();
            format!(" {base} branch: {branch} ")
        },
        _ => title,
    }
}

/// Remove title suffixes before the count loses cells.
fn fitted_ci_panel_title(data: &CiData, cursor: CiTitleCursor, width: u16) -> String {
    let available = usize::from(width.saturating_sub(2));
    let title = ci_panel_title(data, cursor);
    if title.trim().width() <= available {
        return title;
    }
    let title = tui_pane::pane_title(
        "CI runs",
        &PaneTitleCount::Single {
            len:    data.runs.len(),
            cursor: match cursor {
                CiTitleCursor::Hidden => None,
                CiTitleCursor::Visible(position) => Some(position),
            },
        },
    );
    if title.trim().width() <= available {
        return title;
    }
    tui_pane::pane_title(
        "CI runs",
        &PaneTitleCount::Single {
            len:    data.runs.len(),
            cursor: None,
        },
    )
}

fn empty_ci_title(data: &CiData) -> String { data.empty_state.title() }

fn ci_total_header_cell() -> Cell<'static> {
    Cell::from(Line::from("Total").alignment(Alignment::Right))
}

fn compact_ci_header_row() -> Row<'static> {
    let style = Style::default()
        .fg(theme_roles::column_header_color())
        .add_modifier(Modifier::BOLD);
    Row::new(vec![
        Cell::from(" Commit").style(style),
        ci_total_header_cell().style(style),
    ])
}

fn paint_ci_row_selections(
    frame: &mut Frame,
    inner: Rect,
    viewport: &Viewport,
    focus_state: PaneFocusState,
    run_count: usize,
    mode: ColorMode,
) {
    let offset = viewport.scroll_offset();
    for slot in 0..usize::from(inner.height.saturating_sub(1)).min(run_count.saturating_sub(offset))
    {
        theme_roles::paint_selection(
            frame,
            Rect::new(
                inner.x,
                inner.y + 1 + u16::try_from(slot).unwrap_or(u16::MAX),
                inner.width,
                1,
            ),
            tui_pane::selection_state(viewport, offset + slot, focus_state),
            mode,
        );
    }
}

fn render_empty_ci(frame: &mut Frame, area: Rect, data: &CiData) -> PaneFrameChrome {
    let title = empty_ci_title(data);
    let text = title.trim();
    let (message, required_width) = text.strip_prefix("CI runs — ").map_or_else(
        || {
            let fixed_words = match data.empty_state {
                CiEmptyState::NoRunsForBranch(_) => "No CI runs for branch",
                _ => text,
            };
            (text, fixed_words.width())
        },
        |message| (message, "CI runs — ".width() + 2),
    );
    if required_width > usize::from(area.width.saturating_sub(4)) {
        let inner = tui_pane::frame_inner(area);
        let lines = support::word_wrap(message, usize::from(inner.width.saturating_sub(2)));
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .map(|line| Line::from(format!(" {line}")))
                    .collect::<Vec<_>>(),
            )
            .style(Style::default().fg(label_color())),
            inner,
        );
        return empty_ci_chrome(" CI runs ");
    }
    empty_ci_chrome(&title)
}

/// The CI table columns, duration flag and widths for one content and one width.
///
/// [`Ci`] keeps the plan until its content or the pane width changes, so a
/// frame does not infer the columns and widths again.
pub(in crate::tui) struct CiTablePlan {
    width:     u16,
    columns:   Vec<CiDisplayColumn>,
    durations: CiDurations,
    layout:    CiTableLayout,
}

impl CiTablePlan {
    fn build(data: &CiData, width: u16) -> Self {
        let columns = ci_display_columns_for_width(&data.runs, width);
        let durations = ci_display_table_durations(&data.runs, &columns, width);
        let layout = ci_widths_for_mode(data, &columns, durations, width);
        Self {
            width,
            columns,
            durations,
            layout,
        }
    }
}

/// Render a CI pane that has no runs to list, and empty its viewport.
fn render_ci_without_runs(
    frame: &mut Frame,
    area: Rect,
    content: Option<&CiData>,
    viewport: &mut Viewport,
) -> PaneFrameChrome {
    viewport.set_len(0);
    viewport.set_content_area(Rect::ZERO);
    match content {
        Some(data) => render_empty_ci(frame, area, data),
        None => render_empty_ci(
            frame,
            area,
            &CiData {
                runs:           Vec::new(),
                mode_label:     None,
                current_branch: None,
                empty_state:    CiEmptyState::NoRuns,
            },
        ),
    }
}

/// Build one row per CI run. Only the rows that the table can draw get
/// content; the other rows stay empty, so the table keeps its row count.
fn ci_table_rows(
    runs: &[CiRun],
    plan: &CiTablePlan,
    viewport: &Viewport,
    focus_state: PaneFocusState,
    mode: ColorMode,
    table_height: u16,
) -> Vec<Row<'static>> {
    let layout = &plan.layout;
    let widths = layout.widths();
    let commit_width = constraint_width(widths.first()).unwrap_or(CI_COMMIT_MIN_WIDTH);
    let branch_width = constraint_width(widths.get(1)).unwrap_or(CI_BRANCH_MIN_WIDTH);
    let draw_window = support::table_draw_window(
        runs.len(),
        viewport.scroll_offset(),
        viewport.pos(),
        1,
        table_height,
    );
    let mut rows = Vec::with_capacity(runs.len());
    rows.extend(std::iter::repeat_n(Row::default(), draw_window.start));
    rows.extend(
        runs[draw_window.clone()]
            .iter()
            .zip(draw_window.clone())
            .map(|(ci_run, row_index)| {
                #[cfg(test)]
                CI_ROWS_BUILT.with(|built| built.set(built.get() + 1));
                if matches!(layout, CiTableLayout::Standard(_)) {
                    build_ci_data_row(
                        ci_run,
                        &plan.columns,
                        plan.durations,
                        commit_width,
                        branch_width,
                        tui_pane::selection_state(viewport, row_index, focus_state),
                        mode,
                    )
                } else {
                    layout.summary_row(ci_run)
                }
            }),
    );
    rows.extend(std::iter::repeat_n(
        Row::default(),
        runs.len() - draw_window.end,
    ));
    rows
}

pub fn render_ci_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut Ci,
    pane_render_ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = pane_render_ctx.color_mode;
    let ci_focused = pane.focus.is_focused();
    let ci_pane_focus_state = pane.focus.pane_focus_state;
    let (content, table_plan, viewport) = pane.render_parts();
    let Some(ci_data) = content.filter(|data| data.has_runs()) else {
        return render_ci_without_runs(frame, area, content, viewport);
    };

    let cursor = if ci_focused {
        CiTitleCursor::Visible(viewport.pos())
    } else {
        CiTitleCursor::Hidden
    };
    let title = fitted_ci_panel_title(ci_data, cursor, area.width);

    let mut pane_frame_chrome = PaneFrameChrome {
        title,
        focused: ci_focused,
        ..PaneFrameChrome::default()
    };

    let mut inner = tui_pane::frame_inner(area);
    inner.width = inner.width.saturating_sub(1);
    viewport.set_len(ci_data.runs.len());
    viewport.set_content_area(inner);
    viewport.set_viewport_rows(usize::from(inner.height.saturating_sub(1)));

    if table_plan
        .as_ref()
        .is_some_and(|plan| plan.width != inner.width)
    {
        *table_plan = None;
    }
    let plan = table_plan.get_or_insert_with(|| CiTablePlan::build(ci_data, inner.width));
    let layout = &plan.layout;
    let widths = layout.widths();
    let table_area = layout.table_area(inner);
    let rows = ci_table_rows(
        &ci_data.runs,
        plan,
        viewport,
        ci_pane_focus_state,
        mode,
        table_area.height,
    );

    let header = layout.header(&plan.columns);

    let spacing = u16::from(
        !(matches!(layout, CiTableLayout::BranchSummary(_))
            && widths
                .iter()
                .filter_map(|width| constraint_width(Some(width)))
                .sum::<usize>()
                == usize::from(inner.width)),
    );
    let table = Table::new(rows, widths.iter().copied())
        .header(header)
        .column_spacing(spacing)
        .row_highlight_style(Style::default());

    let mut table_state = TableState::default().with_selected(Some(viewport.pos()));
    *table_state.offset_mut() = viewport.scroll_offset();
    frame.render_stateful_widget(table, table_area, &mut table_state);
    viewport.set_scroll_offset(table_state.offset());
    paint_ci_row_selections(
        frame,
        inner,
        viewport,
        ci_pane_focus_state,
        ci_data.runs.len(),
        mode,
    );
    pane_frame_chrome
        .labels
        .extend(tui_pane::overflow_affordance_label(
            area,
            viewport.overflow(),
            Style::default().fg(label_color()),
        ));

    let _ = pane_render_ctx;

    pane_frame_chrome
}

/// The frame for a pane with nothing to list.
///
/// Reported unfocused whatever the pane's own focus is, which is the
/// dim shade `empty_pane_block` drew before the frame was shared.
fn empty_ci_chrome(title: &str) -> PaneFrameChrome {
    PaneFrameChrome {
        title: title.to_string(),
        focused: false,
        ..PaneFrameChrome::default()
    }
}

enum CiTableLayout {
    Standard(Vec<Constraint>),
    BranchSummary(Vec<Constraint>),
    AllSummary(Vec<Constraint>),
    StatusSummary(Vec<Constraint>),
}

impl CiTableLayout {
    fn summary_row(&self, run: &CiRun) -> Row<'static> {
        let widths = self.widths();
        let commit = constraint_width(widths.first()).unwrap_or(0);
        let mut cells = vec![Cell::from(ci_header_label_for_width(
            &format!(" {}", run.commit_title.as_deref().unwrap_or("")),
            commit,
        ))];
        if matches!(self, Self::StatusSummary(_)) {
            cells.clear();
            if widths.is_empty() {
                return Row::new(cells);
            }
        }
        if matches!(self, Self::AllSummary(_)) {
            let branch = constraint_width(widths.get(1)).unwrap_or(0);
            cells.push(Cell::from(ci_header_label_for_width(&run.branch, branch)));
        }
        cells.push(ci_metric_cell(
            &ci_total_seconds(run).map_or_else(|| "—".to_string(), ci::format_secs),
            run.ci_status,
            CiDurations::Shown,
            render::ci_status_style(Some(run.ci_status)),
        ));
        Row::new(cells)
    }

    fn header(&self, cols: &[CiDisplayColumn]) -> Row<'static> {
        match self {
            Self::Standard(widths) => build_ci_header_row(cols, widths),
            Self::BranchSummary(widths) => {
                if constraint_width(widths.first()).unwrap_or(0) < " Commit".width() {
                    Row::new(vec![Cell::from("Commit"), ci_total_header_cell()]).style(
                        Style::default()
                            .fg(theme_roles::column_header_color())
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    compact_ci_header_row()
                }
            },
            Self::AllSummary(widths) => Row::new(vec![
                Cell::from(if constraint_width(widths.first()).unwrap_or(0) == 0 {
                    ""
                } else {
                    " Commit"
                }),
                Cell::from("Branch"),
                ci_total_header_cell(),
            ])
            .style(
                Style::default()
                    .fg(theme_roles::column_header_color())
                    .add_modifier(Modifier::BOLD),
            ),
            Self::StatusSummary(widths) => Row::new(if widths.is_empty() {
                Vec::new()
            } else {
                vec![ci_total_header_cell()]
            })
            .style(
                Style::default()
                    .fg(theme_roles::column_header_color())
                    .add_modifier(Modifier::BOLD),
            ),
        }
    }

    /// A status-only table has no leading-space Commit cell, so it keeps the
    /// one-cell left margin itself when the pane has the room.
    fn table_area(&self, inner: Rect) -> Rect {
        let table_width: usize = self
            .widths()
            .iter()
            .filter_map(|width| constraint_width(Some(width)))
            .sum();
        if matches!(self, Self::StatusSummary(_)) && usize::from(inner.width) > table_width {
            Rect {
                x: inner.x.saturating_add(1),
                width: inner.width.saturating_sub(1),
                ..inner
            }
        } else {
            inner
        }
    }

    fn widths(&self) -> &[Constraint] {
        match self {
            Self::Standard(widths)
            | Self::BranchSummary(widths)
            | Self::AllSummary(widths)
            | Self::StatusSummary(widths) => widths,
        }
    }
}

fn ci_widths_for_mode(
    data: &CiData,
    cols: &[CiDisplayColumn],
    durations: CiDurations,
    width: u16,
) -> CiTableLayout {
    let widths = build_ci_widths(&data.runs, cols, durations, width);
    let fits = ci_table_fixed_width(&data.runs, cols, durations) <= usize::from(width);
    let all = data.mode_label.as_deref() == Some("all");
    let branch_visible = constraint_width(widths.get(1)).unwrap_or(0) >= "Branch".width();
    if fits && (!all || branch_visible) {
        return CiTableLayout::Standard(widths);
    }
    let status = u16::try_from(ci_total_width(&data.runs, CiDurations::Shown)).unwrap_or(u16::MAX);
    if width < status {
        return CiTableLayout::StatusSummary(Vec::new());
    }
    if all
        && width
            >= label_width("Branch")
                .saturating_add(status)
                .saturating_add(2)
    {
        let branch = label_width("Branch").max(width.saturating_sub(status + 2) / 3);
        let remaining = width.saturating_sub(branch + status + 2);
        let commit = if remaining >= label_width(" Commit") {
            remaining
        } else {
            0
        };
        let branch = branch + remaining.saturating_sub(commit);
        return CiTableLayout::AllSummary(vec![
            Constraint::Length(commit),
            Constraint::Length(branch),
            Constraint::Length(status),
        ]);
    }
    if all || data.mode_label.as_deref() == Some("branch") || widths.len() < cols.len() + 4 {
        if width < label_width("Commit").saturating_add(status) {
            return CiTableLayout::StatusSummary(vec![Constraint::Length(status)]);
        }
        let spacing = u16::from(width > label_width("Commit").saturating_add(status));
        let commit = width.saturating_sub(status + spacing);
        return CiTableLayout::BranchSummary(vec![
            Constraint::Length(commit),
            Constraint::Length(status),
        ]);
    }
    CiTableLayout::Standard(widths)
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "tests should fail on invalid fixtures")]
mod tests {
    use ratatui::layout::Constraint;
    use unicode_width::UnicodeWidthStr;

    use super::CI_BRANCH_LONG_MIN_WIDTH;
    use super::CI_COMMIT_LONG_MIN_WIDTH;
    use super::CI_JOB_LABEL_MIN_WIDTH;
    use super::CI_STATUS_GAP_WIDTH;
    use super::CiDisplayColumn;
    use super::CiDurations;
    use super::CiTitleCursor;
    use super::OTHER_JOBS_HEADER;
    use super::build_ci_widths;
    use super::ci_branch_min_width;
    use super::ci_column_data;
    use super::ci_commit_min_width;
    use super::ci_display_columns_for_width;
    use super::ci_display_table_durations;
    use super::ci_grouped_display_columns;
    use super::ci_panel_title;
    use super::ci_status_glyph_width;
    use super::ci_table_fixed_width;
    use super::constraint_width;
    use super::infer_ci_columns;
    use crate::ci::CiJob;
    use crate::ci::CiJobTiming;
    use crate::ci::CiRun;
    use crate::ci::CiStatus;
    use crate::ci::FetchStatus;
    use crate::tui::panes::CiData;
    use crate::tui::panes::CiEmptyState;

    fn ci_run(branch: &str) -> CiRun {
        CiRun {
            run_id:          1,
            created_at:      "2026-04-01T21:00:00-04:00".to_string(),
            branch:          branch.to_string(),
            url:             "https://example.com/run/1".to_string(),
            ci_status:       CiStatus::Passed,
            jobs:            Vec::new(),
            wall_clock_secs: Some(17),
            commit_title:    Some("feat: add box select".to_string()),
            updated_at:      None,
            fetched:         FetchStatus::Fetched,
        }
    }

    fn ci_run_with_jobs(jobs: Vec<CiJob>) -> CiRun {
        CiRun {
            jobs,
            ..ci_run("main")
        }
    }

    fn ci_run_with_title_branch(title: &str, branch: &str, jobs: Vec<CiJob>) -> CiRun {
        CiRun {
            branch: branch.to_string(),
            commit_title: Some(title.to_string()),
            jobs,
            ..ci_run("main")
        }
    }

    fn ci_job(name: &str, seconds: u64, status: CiStatus) -> CiJob {
        CiJob {
            name:      name.to_string(),
            ci_status: status,
            timing:    CiJobTiming::Measured(seconds),
        }
    }

    #[test]
    fn ci_job_durations_keep_cache_fields_and_legacy_text() -> anyhow::Result<()> {
        let mut cached_run = serde_json::to_value(ci_run_with_jobs(Vec::new()))?;
        cached_run["jobs"] = serde_json::json!([
            {"name": "old", "ci_status": "passed", "duration": "unknown"},
            {"name": "empty", "ci_status": "skipped", "duration": "—", "duration_secs": null},
            {"name": "timed", "ci_status": "passed", "duration": " 0s", "duration_secs": 0},
        ]);
        let run: CiRun = serde_json::from_value(cached_run)?;

        for (name, expected) in [("old", "unknown"), ("empty", "—"), ("timed", " 0s")] {
            let column = CiDisplayColumn::Job(name.to_string());
            let data = ci_column_data(&run, &column).expect("cached job should exist");
            assert_eq!(data.duration, expected);
        }

        let jobs = &serde_json::to_value(&run)?["jobs"];
        assert_eq!(jobs[0]["duration"], "unknown");
        assert_eq!(jobs[0]["duration_secs"], serde_json::Value::Null);
        assert_eq!(jobs[1]["duration"], "—");
        assert_eq!(jobs[1]["duration_secs"], serde_json::Value::Null);
        assert_eq!(jobs[2]["duration"], " 0s");
        assert_eq!(jobs[2]["duration_secs"], 0);
        Ok(())
    }

    #[test]
    fn ci_panel_title_omits_all_mode_suffix() {
        let data = CiData {
            runs:           vec![ci_run("main")],
            mode_label:     Some("all".to_string()),
            current_branch: Some("main".to_string()),
            empty_state:    CiEmptyState::NoRuns,
        };

        assert_eq!(
            ci_panel_title(&data, CiTitleCursor::Visible(0)),
            " CI runs (1 of 1) "
        );
    }

    #[test]
    fn ci_panel_title_appends_branch_name_for_branch_mode() {
        let data = CiData {
            runs:           vec![ci_run("main"), ci_run("main")],
            mode_label:     Some("branch".to_string()),
            current_branch: Some("main".to_string()),
            empty_state:    CiEmptyState::NoRuns,
        };

        assert_eq!(
            ci_panel_title(&data, CiTitleCursor::Visible(0)),
            " CI runs (1 of 2) branch: main "
        );
        assert_eq!(
            ci_panel_title(&data, CiTitleCursor::Hidden),
            " CI runs (2) branch: main "
        );
    }

    #[test]
    fn ci_columns_group_shorter_jobs_before_dropping_timings() {
        let runs = vec![ci_run_with_jobs(vec![
            ci_job("fmt", 10, CiStatus::Passed),
            ci_job("clippy", 120, CiStatus::Passed),
            ci_job("benchmark", 900, CiStatus::Passed),
            ci_job("docs", 20, CiStatus::Passed),
            ci_job("mend", 80, CiStatus::Passed),
        ])];
        let cols = infer_ci_columns(&runs);
        let selected =
            std::collections::HashSet::from(["clippy".to_string(), "benchmark".to_string()]);
        let expected_ci_display_columns = ci_grouped_display_columns(&cols, &selected);
        let width = ci_table_fixed_width(&runs, &expected_ci_display_columns, CiDurations::Shown);

        assert!(
            ci_table_fixed_width(
                &runs,
                &cols
                    .iter()
                    .map(|col| CiDisplayColumn::Job(col.name.clone()))
                    .collect::<Vec<_>>(),
                CiDurations::Shown,
            ) > width
        );
        assert_eq!(
            ci_display_columns_for_width(
                &runs,
                u16::try_from(width).expect("grouped CI table width should fit u16"),
            ),
            expected_ci_display_columns
        );
        assert_eq!(
            ci_display_table_durations(
                &runs,
                &expected_ci_display_columns,
                u16::try_from(width).expect("grouped CI table width should fit u16"),
            ),
            CiDurations::Shown
        );
    }

    #[test]
    fn ci_table_duration_visibility_tracks_fixed_column_width() {
        let runs = vec![ci_run_with_jobs(vec![
            ci_job("fmt", 17, CiStatus::Passed),
            ci_job("clippy", 21, CiStatus::Passed),
        ])];
        let cols = vec![
            CiDisplayColumn::Job("fmt".to_string()),
            CiDisplayColumn::Job("clippy".to_string()),
        ];

        assert_eq!(
            ci_display_table_durations(&runs, &cols, 20),
            CiDurations::Hidden
        );
        assert_eq!(
            ci_display_table_durations(&runs, &cols[..1], 80),
            CiDurations::Shown
        );
        assert_eq!(
            super::ci_total_width(&runs, CiDurations::Hidden),
            "Total".len().max(ci_status_glyph_width())
        );
    }

    #[test]
    fn ci_job_headers_use_combined_duration_status_width() {
        let runs = vec![ci_run_with_jobs(vec![ci_job(
            "Format Check",
            18,
            CiStatus::Passed,
        )])];
        let cols = vec![CiDisplayColumn::Job("Format Check".to_string())];
        let baseline_width = super::ci_duration_width(&runs, &cols[0], CiDurations::Shown);
        let target_width = "Format Check".len();
        let inner_width =
            ci_table_fixed_width(&runs, &cols, CiDurations::Shown) + target_width - baseline_width;

        let widths = build_ci_widths(
            &runs,
            &cols,
            CiDurations::Shown,
            u16::try_from(inner_width).expect("CI header width fixture should fit u16"),
        );
        let job_width = constraint_width(widths.get(3)).unwrap_or(0);

        assert_eq!(job_width, target_width);
        assert_eq!(cols[0].header_label_for_width(job_width), "Format Check");
    }

    #[test]
    fn ci_job_header_minimum_includes_status_area() {
        let runs = vec![ci_run_with_jobs(vec![ci_job(
            "Format Check",
            18,
            CiStatus::Passed,
        )])];
        let cols = vec![CiDisplayColumn::Job("Format Check".to_string())];
        let expected_min =
            cols[0].header_min_label().width() + CI_STATUS_GAP_WIDTH + ci_status_glyph_width();

        assert_eq!(
            super::ci_duration_width(&runs, &cols[0], CiDurations::Shown),
            expected_min
        );

        let widths = build_ci_widths(
            &runs,
            &cols,
            CiDurations::Shown,
            u16::try_from(ci_table_fixed_width(&runs, &cols, CiDurations::Shown))
                .expect("CI minimum header fixture width should fit u16"),
        );
        let job_width = constraint_width(widths.get(3)).unwrap_or(0);

        assert!(job_width >= expected_min);
        assert!(cols[0].header_label_for_width(job_width).width() > CI_JOB_LABEL_MIN_WIDTH);
    }

    #[test]
    fn ci_other_column_sums_duration_and_combines_status() {
        let run = ci_run_with_jobs(vec![
            ci_job("fmt", 10, CiStatus::Passed),
            ci_job("docs", 20, CiStatus::Failed),
            ci_job("benchmark", 900, CiStatus::Passed),
        ]);
        let other = CiDisplayColumn::Other {
            jobs: vec!["fmt".to_string(), "docs".to_string()],
        };

        let data = ci_column_data(&run, &other).expect("other CI column should summarize jobs");

        assert_eq!(data.duration, "30s");
        assert_eq!(data.status, CiStatus::Failed);
    }

    #[test]
    fn ci_description_min_widths_grow_for_long_commit_and_branch_values() {
        let runs = vec![ci_run_with_title_branch(
            "Allow for querying supported sample counts in Msaa",
            "special-case-activities-now",
            vec![ci_job("fmt", 10, CiStatus::Passed)],
        )];
        let cols = ci_display_columns_for_width(&runs, 120);
        let widths = build_ci_widths(&runs, &cols, CiDurations::Shown, 120);

        assert_eq!(ci_commit_min_width(&runs), CI_COMMIT_LONG_MIN_WIDTH);
        assert_eq!(ci_branch_min_width(&runs), CI_BRANCH_LONG_MIN_WIDTH);
        assert!(
            constraint_width(widths.first()).unwrap_or(0) >= CI_COMMIT_LONG_MIN_WIDTH,
            "long commit titles should reserve a useful prefix"
        );
        assert!(
            constraint_width(widths.get(1)).unwrap_or(0) >= CI_BRANCH_LONG_MIN_WIDTH,
            "long branch names should reserve a useful prefix"
        );
    }

    #[test]
    fn ci_description_min_widths_stay_compact_for_short_values() {
        let runs = vec![ci_run_with_title_branch(
            "CI",
            "main",
            vec![ci_job("fmt", 10, CiStatus::Passed)],
        )];

        assert_eq!(ci_commit_min_width(&runs), " Commit".len());
        assert_eq!(ci_branch_min_width(&runs), "Branch".len());
    }

    #[test]
    fn ci_bevy_cached_shape_keeps_runtime_headers_and_timings_in_width() {
        let runs = bevy_cached_ci_runs();
        let width = 180;
        let cols = ci_display_columns_for_width(&runs, width);

        assert!(
            cols.iter()
                .any(|col| matches!(col, CiDisplayColumn::Other { .. })),
            "real Bevy cache shape should group short-runtime jobs into Other"
        );
        assert_eq!(
            ci_display_table_durations(&runs, &cols, width),
            CiDurations::Shown
        );

        let widths = build_ci_widths(&runs, &cols, CiDurations::Shown, width);
        let rendered_width = widths
            .iter()
            .map(|constraint| match constraint {
                Constraint::Length(width) => usize::from(*width),
                _ => 0,
            })
            .sum::<usize>()
            + widths.len().saturating_sub(1);

        assert!(
            rendered_width <= usize::from(width),
            "rendered width {rendered_width} should fit in {width}"
        );
    }

    #[test]
    fn ci_bevy_cached_shape_uses_slack_for_longer_headers() {
        let runs = bevy_cached_ci_runs();
        let width = 220;
        let cols = ci_display_columns_for_width(&runs, width);
        let widths = build_ci_widths(&runs, &cols, CiDurations::Shown, width);

        let labels: Vec<String> = cols
            .iter()
            .enumerate()
            .map(|(i, ci_display_column)| {
                let width = constraint_width(widths.get(3 + i)).unwrap_or(CI_JOB_LABEL_MIN_WIDTH);
                ci_display_column.header_label_for_width(width)
            })
            .collect();

        assert!(
            labels
                .iter()
                .any(|label| label.chars().count() > CI_JOB_LABEL_MIN_WIDTH),
            "at least one Bevy CI job header should expand beyond the minimum: {labels:?}"
        );
        assert!(labels.iter().any(|label| label == OTHER_JOBS_HEADER));
    }

    #[allow(
        clippy::too_many_lines,
        reason = "fixture mirrors the cached Bevy CI shape that exposed the layout bug"
    )]
    fn bevy_cached_ci_runs() -> Vec<CiRun> {
        vec![
            ci_run_with_title_branch(
                "CI - PR Comments",
                "main",
                vec![
                    ci_job("msrv", 0, CiStatus::Skipped),
                    ci_job("missing-features", 0, CiStatus::Skipped),
                    ci_job("missing-examples", 0, CiStatus::Skipped),
                ],
            ),
            ci_run_with_title_branch(
                "Resolve `FontSource`s on changes",
                "reresolve-font-sources-on-font-asset-changes",
                vec![
                    ci_job("check-unused-dependencies", 0, CiStatus::Skipped),
                    ci_job(
                        "build-without-default-features-status",
                        0,
                        CiStatus::Skipped,
                    ),
                    ci_job("build-without-default-features", 0, CiStatus::Skipped),
                    ci_job("build-and-install-on-iOS", 0, CiStatus::Skipped),
                    ci_job(
                        "check-example-showcase-patches-still-work",
                        0,
                        CiStatus::Skipped,
                    ),
                    ci_job("run-examples-on-wasm", 0, CiStatus::Skipped),
                    ci_job("build-android", 0, CiStatus::Skipped),
                ],
            ),
            ci_run_with_title_branch(
                "Specular aa",
                "specular-aa",
                vec![
                    ci_job("run-examples-macos-metal", 568, CiStatus::Passed),
                    ci_job("run-examples-linux-vulkan", 0, CiStatus::Skipped),
                    ci_job("Compare Windows screenshots", 0, CiStatus::Skipped),
                    ci_job("Compare Linux screenshots", 0, CiStatus::Skipped),
                    ci_job("run-examples-on-windows-dx12", 0, CiStatus::Skipped),
                    ci_job("Compare Macos screenshots", 0, CiStatus::Skipped),
                ],
            ),
            ci_run_with_title_branch(
                "Specular aa",
                "specular-aa",
                vec![
                    ci_job("check-bans", 142, CiStatus::Passed),
                    ci_job("check-advisories", 142, CiStatus::Passed),
                    ci_job("check-licenses", 136, CiStatus::Passed),
                    ci_job("check-sources", 144, CiStatus::Passed),
                ],
            ),
            ci_run_with_title_branch(
                "Specular aa",
                "specular-aa",
                vec![
                    ci_job("CodeQL Analyze (rust)", 244, CiStatus::Passed),
                    ci_job("zizmor", 18, CiStatus::Passed),
                    ci_job("CodeQL Analyze (actions)", 49, CiStatus::Passed),
                ],
            ),
            ci_run_with_title_branch(
                "Allow for querying supported sample counts in Msaa",
                "msaa-sample-count-validation",
                vec![
                    ci_job("CodeQL Analyze (rust)", 236, CiStatus::Passed),
                    ci_job("zizmor", 22, CiStatus::Passed),
                    ci_job("CodeQL Analyze (actions)", 50, CiStatus::Passed),
                ],
            ),
            ci_run_with_title_branch(
                "Specular aa",
                "specular-aa",
                vec![
                    ci_job("check-doc", 743, CiStatus::Passed),
                    ci_job("check-missing-examples-in-docs", 27, CiStatus::Passed),
                    ci_job("toml", 8, CiStatus::Passed),
                    ci_job("typos", 11, CiStatus::Passed),
                    ci_job("build (macos-latest)", 1162, CiStatus::Passed),
                    ci_job("check-release-content", 30, CiStatus::Passed),
                    ci_job("build (windows-latest)", 1520, CiStatus::Passed),
                    ci_job("build (ubuntu-latest)", 860, CiStatus::Passed),
                    ci_job("ci", 397, CiStatus::Passed),
                    ci_job("miri", 1140, CiStatus::Passed),
                    ci_job("check-bevy-internal-imports", 7, CiStatus::Passed),
                    ci_job("markdownlint", 91, CiStatus::Passed),
                    ci_job("check-missing-features-in-docs", 0, CiStatus::Skipped),
                    ci_job("check-compiles-no-std-examples", 58, CiStatus::Passed),
                    ci_job(
                        "check-compiles-no-std-portable-atomic",
                        56,
                        CiStatus::Passed,
                    ),
                    ci_job("check-compiles-no-std", 77, CiStatus::Passed),
                    ci_job("check-compiles", 668, CiStatus::Passed),
                    ci_job("build-wasm-atomics", 129, CiStatus::Passed),
                    ci_job("build-wasm", 148, CiStatus::Passed),
                    ci_job("msrv", 146, CiStatus::Passed),
                ],
            ),
        ]
    }
}

#[cfg(test)]
mod margin_title_tests {
    use anyhow::Context;
    use tui_pane::ColorMode;

    use crate::tui::panes::CiData;
    use crate::tui::panes::CiEmptyState;
    use crate::tui::panes::PaneId;
    use crate::tui::test_support;

    #[test]
    fn empty_ci_titles_keep_the_fixed_words_at_narrow_window_widths() -> anyhow::Result<()> {
        for (window, pane_width) in [(80, 34), (95, 41)] {
            let mut app = test_support::project_app();
            app.framework.color_mode = ColorMode::Colored;
            for (state, expected) in [
                (CiEmptyState::Fetching, "CI runs — loading…"),
                (CiEmptyState::Loading, "CI runs — loading…"),
                (CiEmptyState::NoRuns, "No CI runs"),
                (
                    CiEmptyState::NoWorkflowConfigured,
                    "No CI workflow configured",
                ),
                (CiEmptyState::NotGitRepo, "CI runs — not a git repo"),
                (
                    CiEmptyState::RequiresGithubRemote,
                    "CI runs — no GitHub remote",
                ),
                (CiEmptyState::Unreadable, "CI runs — unreadable"),
                (
                    CiEmptyState::NoRunsForBranch("verify_a_very_long_branch_name".to_string()),
                    "No CI runs for branch",
                ),
            ] {
                let branch = matches!(state, CiEmptyState::NoRunsForBranch(_));
                app.ci.set_content(CiData {
                    runs:           Vec::new(),
                    mode_label:     None,
                    current_branch: None,
                    empty_state:    state,
                });
                let buffer = test_support::draw_pane_in_window(
                    &mut app,
                    PaneId::CiRuns,
                    window,
                    pane_width,
                )?;
                let title = test_support::rows(&buffer)
                    .into_iter()
                    .next()
                    .context("CI title")?;
                assert!(title.contains(expected), "{window}: {title}");
                if branch {
                    assert!(title.contains('…'), "{title}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn narrow_empty_ci_titles_move_the_message_into_the_body() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        for mode in [ColorMode::Colored, ColorMode::NoColor] {
            app.framework.color_mode = mode;
            for (width, state) in [
                (15, CiEmptyState::Fetching),
                (15, CiEmptyState::Loading),
                (15, CiEmptyState::NotGitRepo),
                (15, CiEmptyState::RequiresGithubRemote),
                (15, CiEmptyState::Unreadable),
                (13, CiEmptyState::Fetching),
                (13, CiEmptyState::Loading),
                (13, CiEmptyState::NotGitRepo),
                (13, CiEmptyState::RequiresGithubRemote),
                (13, CiEmptyState::Unreadable),
                (13, CiEmptyState::NoRuns),
                (13, CiEmptyState::NoWorkflowConfigured),
                (13, CiEmptyState::NoRunsForBranch("fleet".to_string())),
            ] {
                let title = state.title();
                let message = title
                    .trim()
                    .strip_prefix("CI runs — ")
                    .unwrap_or_else(|| title.trim())
                    .to_string();
                app.ci.set_content(CiData {
                    runs:           Vec::new(),
                    mode_label:     None,
                    current_branch: None,
                    empty_state:    state,
                });
                let buffer =
                    test_support::draw_pane_in_window(&mut app, PaneId::CiRuns, 60, width)?;
                let rows = test_support::rows(&buffer);
                assert!(rows[0].contains(" CI runs "), "{rows:?}");
                assert!(!rows[0].contains('…'), "{rows:?}");
                let body = rows[1..rows.len() - 1]
                    .iter()
                    .map(|row| row.trim_matches(['│', '┃', ' ']))
                    .filter(|row| !row.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                assert_eq!(
                    body.split_whitespace().collect::<String>(),
                    message.split_whitespace().collect::<String>()
                );
            }
        }
        Ok(())
    }
    #[test]
    fn ci_run_totals_keep_a_blank_cell_before_the_border() -> anyhow::Result<()> {
        for (window, pane_width) in [(80, 34), (95, 41)] {
            let mut app = test_support::project_app();
            app.framework.color_mode = ColorMode::Colored;
            app.ci.set_content(CiData {
                runs:           vec![crate::ci::CiRun {
                    run_id:          1,
                    created_at:      "2026-04-01T21:00:00-04:00".to_string(),
                    branch:          "main".to_string(),
                    url:             "https://example.com/run/1".to_string(),
                    ci_status:       crate::ci::CiStatus::Passed,
                    jobs:            Vec::new(),
                    wall_clock_secs: Some(1155),
                    commit_title:    Some("A long commit title that needs to fit".to_string()),
                    updated_at:      None,
                    fetched:         crate::ci::FetchStatus::Fetched,
                }],
                mode_label:     Some("branch".to_string()),
                current_branch: None,
                empty_state:    CiEmptyState::NoRuns,
            });
            let buffer =
                test_support::draw_pane_in_window(&mut app, PaneId::CiRuns, window, pane_width)?;
            let total = test_support::position(&buffer, "Total")?;
            test_support::position(&buffer, "19m 15s")?;
            for y in total.1..=total.1 + 1 {
                assert_eq!(
                    buffer[(pane_width - 2, y)].symbol(),
                    " ",
                    "{window}: {:?}",
                    test_support::rows(&buffer)
                );
                assert_eq!(buffer[(pane_width - 1, y)].symbol(), "│");
            }
        }
        Ok(())
    }
    #[test]
    fn wide_ci_commit_uses_the_space_before_the_single_margin_cell() -> anyhow::Result<()> {
        let mut app = test_support::project_app();
        app.framework.color_mode = ColorMode::Colored;
        app.ci.set_content(CiData {
            runs:           vec![crate::ci::CiRun {
                run_id:          1,
                created_at:      "2026-04-01T21:00:00-04:00".to_string(),
                branch:          "main".to_string(),
                url:             "https://example.com/run/1".to_string(),
                ci_status:       crate::ci::CiStatus::Passed,
                jobs:            Vec::new(),
                wall_clock_secs: Some(5),
                commit_title:    Some("A long commit title that needs more space ".repeat(4)),
                updated_at:      None,
                fetched:         crate::ci::FetchStatus::Fetched,
            }],
            mode_label:     Some("branch".to_string()),
            current_branch: None,
            empty_state:    CiEmptyState::NoRuns,
        });
        let buffer = test_support::draw_pane_in_window(&mut app, PaneId::CiRuns, 160, 95)?;
        let total = test_support::position(&buffer, "Total")?;
        assert_eq!(total.0 + 5, 93, "{:?}", test_support::rows(&buffer));
        assert_eq!(buffer[(93, total.1)].symbol(), " ");
        let rows = test_support::rows(&buffer);
        assert!(rows[usize::from(total.1 + 1)].contains('…'), "{rows:?}");
        Ok(())
    }
}
