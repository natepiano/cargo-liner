use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use tui_pane::ACTIVITY_SPINNER;
use tui_pane::ColorMode;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::PaneFrameLabel;
use tui_pane::PaneSelectionState;
use tui_pane::PaneTitleCount;
use tui_pane::RuleTitle;
use tui_pane::Viewport;
use tui_pane::VisualRowSpan;
use tui_pane::accent_color;
use tui_pane::error_color;
use tui_pane::inactive_border_color;
use tui_pane::inactive_title_color;
use tui_pane::label_color;
use tui_pane::on_error_color;
use tui_pane::success_color;
use tui_pane::title_color;
use tui_pane::warning_color;
use unicode_width::UnicodeWidthStr;

use super::GitPane;
use super::constants::GIT_DATE_CENTURY_DIGITS;
use super::constants::GIT_DATE_PATTERN;
use super::constants::GIT_EMPTY_TEXT_MARGIN;
use super::constants::GIT_LOADING_TEXT;
use super::constants::GIT_NOT_REPOSITORY_TEXT;
use crate::constants::GIT_LOCAL;
use crate::constants::NO_REMOTE_SYNC;
use crate::constants::SECONDS_PER_MINUTE;
use crate::project::AheadBehind;
use crate::project::CommitDate;
use crate::project::Comparison;
use crate::project::FirstCommit;
use crate::project::GitStatus;
use crate::project::PinnedCommit;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestObservationTime;
use crate::project::TrackedRef;
use crate::tui::panes;
use crate::tui::panes::DescriptionBlock;
use crate::tui::panes::DetailField;
use crate::tui::panes::EmptyDescriptionBehavior;
use crate::tui::panes::GitData;
#[cfg(test)]
use crate::tui::panes::PullRequestPolling;
use crate::tui::panes::PullRequestRow;
use crate::tui::panes::PullRequestSection;
use crate::tui::panes::PullRequestSectionState;
use crate::tui::panes::QuotaObservation;
use crate::tui::panes::RemoteRow;
use crate::tui::panes::RenderStyles;
use crate::tui::panes::SyncedDescriptionHeight;
use crate::tui::panes::WorktreeInfo;
use crate::tui::panes::constants::BRANCH_HEADER;
use crate::tui::panes::constants::FIT_TEXT_ELLIPSIS;
use crate::tui::panes::constants::MIN_FLEX_COL;
use crate::tui::panes::constants::PULL_REQUEST_BRANCH_HEADER;
use crate::tui::panes::constants::PULL_REQUEST_MIN_TITLE_WIDTH;
use crate::tui::panes::constants::PULL_REQUEST_NUMBER_HEADER;
use crate::tui::panes::constants::PULL_REQUEST_STATUS_HEADER;
use crate::tui::panes::constants::PULL_REQUEST_TITLE_HEADER;
use crate::tui::panes::constants::REMOTE_ICON_COL;
use crate::tui::panes::constants::REMOTES_NAME_HEADER;
use crate::tui::panes::constants::REMOTES_URL_HEADER;
use crate::tui::panes::constants::SYNC_HEADER;
use crate::tui::panes::constants::TRACKED_HEADER;
use crate::tui::panes::constants::WORKTREES_NAME_HEADER;
use crate::tui::panes::pane_data;
use crate::tui::panes::pane_data::GitCheckout;
use crate::tui::panes::pane_data::GitProbe;
use crate::tui::panes::pane_data::GitReadHealth;
#[cfg(not(test))]
use crate::tui::panes::pane_data::PullRequestPolling;
use crate::tui::panes::pane_data::RemoteRows;
use crate::tui::panes::support;
use crate::tui::panes::support::DetailSectionHeaders;
use crate::tui::render;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::state::AvailabilityStatus;
use crate::tui::theme_roles;

static MIN_FITTED_TEXT_WIDTH: LazyLock<usize> = LazyLock::new(|| FIT_TEXT_ELLIPSIS.width() + 1);
pub(super) static SPLIT_ROW_MIN_INNER_WIDTH: LazyLock<usize> =
    LazyLock::new(|| 2 * *MIN_FITTED_TEXT_WIDTH + 3);

struct GitRenderCtx<'a> {
    data:              &'a GitData,
    fields:            &'a [DetailField],
    pane:              &'a Viewport,
    focus:             PaneFocusState,
    styles:            &'a RenderStyles,
    row_offset:        usize,
    animation_elapsed: Duration,
}

/// Which section a flat `pos()` index lives in, plus the offset within
/// that section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Flat(usize),
    PullRequest(usize),
    Remote(usize),
    Worktree(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitSectionPosition {
    OutsideSections,
    InSection(Section),
}

#[derive(Clone, Copy)]
enum GitSectionSelection {
    NoFocusedSection,
    Focused(Section),
}

const fn section_for_pos(
    pos: usize,
    flat_len: usize,
    pull_requests_len: usize,
    remotes_len: usize,
    worktrees_len: usize,
) -> GitSectionPosition {
    if pos < flat_len {
        GitSectionPosition::InSection(Section::Flat(pos))
    } else if pos < flat_len + pull_requests_len {
        GitSectionPosition::InSection(Section::PullRequest(pos - flat_len))
    } else if pos < flat_len + pull_requests_len + remotes_len {
        GitSectionPosition::InSection(Section::Remote(pos - flat_len - pull_requests_len))
    } else if pos < flat_len + pull_requests_len + remotes_len + worktrees_len {
        GitSectionPosition::InSection(Section::Worktree(
            pos - flat_len - pull_requests_len - remotes_len,
        ))
    } else {
        GitSectionPosition::OutsideSections
    }
}

pub(super) fn git_label_width(fields: &[DetailField]) -> usize {
    fields
        .iter()
        .map(|field| field.label().width())
        .max()
        .unwrap_or(0)
        .max(8)
}

/// A section separator to render as an overlay rule after the paragraph
/// (so its `├`/`┤` endcaps can overlap the outer pane's vertical borders).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionFocus {
    Focused,
    Unfocused,
}

impl From<bool> for SectionFocus {
    fn from(focused: bool) -> Self {
        if focused {
            Self::Focused
        } else {
            Self::Unfocused
        }
    }
}

struct SectionRule {
    inner_y:       usize,
    title:         String,
    section_focus: SectionFocus,
}

impl SectionRule {
    fn label(&self, area: Rect, style: Style) -> PaneFrameLabel {
        PaneFrameLabel {
            area,
            text: section_title_with_count(&self.title, usize::from(area.width)),
            style,
        }
    }
}

/// Result of building the Git pane paragraph, used to register row
/// hitboxes at the correct screen rows after rendering.
struct GitRenderLayout {
    content_height: usize,
    scroll_offset:  usize,
    row_spans:      Vec<VisualRowSpan>,
}

/// Mutable accumulators threaded through the per-section builders.
struct SectionAccum<'a> {
    lines:               &'a mut Vec<Line<'static>>,
    focused_output_line: &'a mut usize,
    section_rules:       &'a mut Vec<SectionRule>,
    row_spans:           &'a mut Vec<VisualRowSpan>,
}

fn render_git_column_inner(
    frame: &mut Frame,
    ctx: &GitRenderCtx<'_>,
    outer_area: Rect,
    inner_area: Rect,
    chrome: &mut PaneFrameChrome,
) -> GitRenderLayout {
    let flat_len = ctx.fields.len();
    let pull_requests_len = ctx.data.pull_requests.rows.len();
    let remotes_len = ctx.data.remotes.listed().len();
    let worktrees_len = ctx.data.worktrees.len();
    let current_section = if matches!(ctx.focus, PaneFocusState::Active)
        && let Some(pos) = ctx.pane.pos().checked_sub(ctx.row_offset)
    {
        match section_for_pos(pos, flat_len, pull_requests_len, remotes_len, worktrees_len) {
            GitSectionPosition::InSection(section) => GitSectionSelection::Focused(section),
            GitSectionPosition::OutsideSections => GitSectionSelection::NoFocusedSection,
        }
    } else {
        GitSectionSelection::NoFocusedSection
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut focused_output_line: usize = 0;
    let mut section_rules: Vec<SectionRule> = Vec::new();
    let mut row_spans: Vec<VisualRowSpan> =
        Vec::with_capacity(flat_len + pull_requests_len + remotes_len + worktrees_len);

    let mut accum = SectionAccum {
        lines:               &mut lines,
        focused_output_line: &mut focused_output_line,
        section_rules:       &mut section_rules,
        row_spans:           &mut row_spans,
    };

    render_flat_fields(
        &mut accum,
        current_section,
        &RenderFlatArgs {
            data:        ctx.data,
            fields:      ctx.fields,
            pane:        ctx.pane,
            focus:       ctx.focus,
            styles:      ctx.styles,
            area_width:  inner_area.width,
            area_height: inner_area.height,
            label_width: git_label_width(ctx.fields),
            row_offset:  ctx.row_offset,
        },
    );
    append_pull_requests_section(&mut accum, ctx, flat_len, current_section, inner_area.width);
    // `sync_col_layout` computes one `SyncColLayout` for `append_remotes_section` and
    // `append_worktrees_section`, aligning their Branch, Tracked and Sync columns vertically.
    let sync_layout = sync_col_layout(
        ctx.data.remotes.listed(),
        &ctx.data.worktrees,
        usize::from(inner_area.width),
    );
    let remote_layout = remote_col_layout(ctx.data, usize::from(inner_area.width));
    append_remotes_section(
        &mut accum,
        ctx,
        flat_len,
        pull_requests_len,
        current_section,
        &remote_layout,
    );
    append_worktrees_section(
        &mut accum,
        ctx,
        flat_len,
        pull_requests_len,
        remotes_len,
        current_section,
        &sync_layout,
    );

    let scroll_y = paginate_git_column(
        &mut lines,
        &mut row_spans,
        &mut section_rules,
        focused_output_line,
        inner_area.height,
        ctx.focus,
    );
    let content_height = lines.len();
    frame.render_widget(Paragraph::new(lines).scroll((scroll_y, 0)), inner_area);
    paint_git_row_selections(frame, ctx, inner_area, scroll_y, &row_spans);
    push_section_overlays(&section_rules, scroll_y, outer_area, inner_area, chrome);
    GitRenderLayout {
        content_height,
        scroll_offset: usize::from(scroll_y),
        row_spans,
    }
}

fn paginate_git_column(
    lines: &mut Vec<Line<'static>>,
    row_spans: &mut [VisualRowSpan],
    section_rules: &mut [SectionRule],
    focused_line: usize,
    height: u16,
    focus: PaneFocusState,
) -> u16 {
    let headers =
        support::detail_header_groups(row_spans, section_rules.iter().map(|rule| rule.inner_y));
    let repeated: Vec<_> = section_rules
        .iter()
        .filter_map(|rule| {
            row_spans
                .iter()
                .find(|span| span.start_y >= rule.inner_y)
                .map(|row| VisualRowSpan {
                    start_y: rule.inner_y,
                    height:  row.start_y - rule.inner_y,
                })
        })
        .collect();
    let pages = if repeated.is_empty() {
        support::paginate_detail_lines(lines, row_spans, &headers, focused_line, height, focus)
    } else {
        support::paginate_detail_sections(
            lines,
            row_spans,
            &DetailSectionHeaders {
                groups:   &headers,
                repeated: &repeated,
            },
            focused_line,
            height,
            focus,
        )
    };
    for span in row_spans {
        pages.place_span(span);
    }
    for rule in section_rules {
        rule.inner_y = pages.line_y(rule.inner_y);
    }
    pages.scroll_offset
}

fn paint_git_row_selections(
    frame: &mut Frame,
    ctx: &GitRenderCtx<'_>,
    inner_area: Rect,
    scroll_y: u16,
    row_spans: &[VisualRowSpan],
) {
    for (index, span) in row_spans.iter().enumerate() {
        let start = span.start_y.max(usize::from(scroll_y));
        let end = (span.start_y + span.height)
            .min(usize::from(scroll_y) + usize::from(inner_area.height));
        if start < end {
            let area = Rect::new(
                inner_area.x,
                inner_area.y + u16::try_from(start - usize::from(scroll_y)).unwrap_or(u16::MAX),
                inner_area.width,
                u16::try_from(end - start).unwrap_or(u16::MAX),
            );
            theme_roles::paint_selection(
                frame,
                area,
                tui_pane::selection_state(ctx.pane, ctx.row_offset + index, ctx.focus),
                ctx.styles.chrome.color_mode,
            );
        }
    }
}

fn append_remotes_section(
    accum: &mut SectionAccum<'_>,
    ctx: &GitRenderCtx<'_>,
    flat_len: usize,
    pull_requests_len: usize,
    current_section: GitSectionSelection,
    layout: &SyncColLayout,
) {
    let mode = ctx.styles.chrome.color_mode;
    if ctx.data.remotes.listed().is_empty() {
        return;
    }
    let section_focus = SectionFocus::from(matches!(
        current_section,
        GitSectionSelection::Focused(Section::Remote(_))
    ));
    let cursor = match current_section {
        GitSectionSelection::Focused(Section::Remote(i)) => Some(i),
        _ => None,
    };
    let title = section_title_text("Remotes", ctx.data.remotes.listed().len(), cursor);
    // Push a blank spacer into `accum.lines`, then record `SectionRule::inner_y` and reserve its
    // placeholder line for the overlay.
    accum.lines.push(Line::from(Span::raw(String::new())));
    accum.section_rules.push(SectionRule {
        inner_y: accum.lines.len(),
        title,
        section_focus,
    });
    accum.lines.push(Line::from(Span::raw(String::new())));
    render_remote_header(accum.lines, layout, section_focus);
    let active = matches!(ctx.focus, PaneFocusState::Active);
    for (i, remote) in ctx.data.remotes.listed().iter().enumerate() {
        let row_index = ctx.row_offset + flat_len + pull_requests_len + i;
        accum.row_spans.push(VisualRowSpan {
            start_y: accum.lines.len(),
            height:  1,
        });
        if active && row_index == ctx.pane.pos() {
            *accum.focused_output_line = accum.lines.len();
        }
        let selection = tui_pane::selection_state(ctx.pane, row_index, ctx.focus);
        accum.lines.push(
            remote_row_line(remote, layout, selection, mode)
                .style(theme_roles::selection_style(selection, mode)),
        );
    }
}

fn append_pull_requests_section(
    accum: &mut SectionAccum<'_>,
    ctx: &GitRenderCtx<'_>,
    flat_len: usize,
    current_section: GitSectionSelection,
    area_width: u16,
) {
    let mode = ctx.styles.chrome.color_mode;
    let section = &ctx.data.pull_requests;
    if section.rows.is_empty()
        && matches!(section.state, PullRequestSectionState::HiddenConfirmedEmpty)
    {
        return;
    }
    let section_focus = SectionFocus::from(matches!(
        current_section,
        GitSectionSelection::Focused(Section::PullRequest(_))
    ));
    let cursor = match current_section {
        GitSectionSelection::Focused(Section::PullRequest(i)) => Some(i),
        _ => None,
    };
    let mut title = match section.state {
        PullRequestSectionState::Loading | PullRequestSectionState::Unavailable => {
            "Pull Requests".to_string()
        },
        PullRequestSectionState::Loaded
        | PullRequestSectionState::Stale
        | PullRequestSectionState::HiddenConfirmedEmpty => {
            section_title_text("Pull Requests", section.rows.len(), cursor)
        },
    };
    if matches!(
        section.completeness,
        Some(PullRequestCompleteness::Truncated { .. })
    ) {
        title.push_str(" +");
    }
    accum.lines.push(Line::from(Span::raw(String::new())));
    accum.section_rules.push(SectionRule {
        inner_y: accum.lines.len(),
        title,
        section_focus,
    });
    accum.lines.push(Line::from(Span::raw(String::new())));

    if section.rows.is_empty() {
        let style = Style::default().fg(inactive_title_color());
        accum.lines.extend(
            message_rows(&pull_request_status_text(section), area_width)
                .into_iter()
                .map(|row| Line::from(Span::styled(format!(" {row}"), style))),
        );
        return;
    }

    let col_widths = pull_request_col_widths(&section.rows, area_width, ctx.animation_elapsed);
    render_pull_request_header(accum.lines, &col_widths, section_focus);
    let active = matches!(ctx.focus, PaneFocusState::Active);
    for (i, row) in section.rows.iter().enumerate() {
        let row_index = ctx.row_offset + flat_len + i;
        let start_y = accum.lines.len();
        if active && row_index == ctx.pane.pos() {
            *accum.focused_output_line = start_y;
        }
        let selection = tui_pane::selection_state(ctx.pane, row_index, ctx.focus);
        accum.lines.push(
            pull_request_row_line(row, &col_widths, selection, ctx.animation_elapsed, mode)
                .style(theme_roles::selection_style(selection, mode)),
        );
        accum.row_spans.push(VisualRowSpan { start_y, height: 1 });
    }
    if matches!(
        section.completeness,
        Some(PullRequestCompleteness::Truncated { .. })
    ) {
        accum.lines.push(Line::from(Span::styled(
            " more pull requests not shown".to_string(),
            Style::default().fg(warning_color()),
        )));
    }
}

fn pull_request_status_text(section: &PullRequestSection) -> String {
    match section.state {
        PullRequestSectionState::Loading => "loading pull requests".to_string(),
        PullRequestSectionState::Unavailable => section.unavailable_reason.map_or_else(
            || "pull requests unavailable".to_string(),
            |reason| format!("pull requests unavailable: {}", reason.label()),
        ),
        PullRequestSectionState::Stale => section.unavailable_reason.map_or_else(
            || "stale pull requests".to_string(),
            |reason| {
                let fetched = match &section.fetched_at {
                    PullRequestObservationTime::Unrecorded => String::new(),
                    PullRequestObservationTime::RecordedAt(time) => format!("; fetched {time}"),
                };
                format!("stale pull requests: {}{fetched}", reason.label())
            },
        ),
        PullRequestSectionState::Loaded | PullRequestSectionState::HiddenConfirmedEmpty => {
            String::new()
        },
    }
}

struct PullRequestColWidths {
    number: usize,
    status: usize,
    branch: usize,
    title:  usize,
}

/// `pull_request_col_widths` allocates both columns from one `BranchTitleCapacity`.
enum BranchTitleCapacity {
    Preferred,
    ReserveTitle,
    BranchOnly,
}

fn pull_request_col_widths(
    rows: &[PullRequestRow],
    area_width: u16,
    animation_elapsed: Duration,
) -> PullRequestColWidths {
    let number = rows
        .iter()
        .map(|row| format!("#{}", row.number).width())
        .max()
        .unwrap_or(0)
        .max(PULL_REQUEST_NUMBER_HEADER.width());
    let status = rows
        .iter()
        .map(|row| pull_request_state_text(row, animation_elapsed).width())
        .max()
        .unwrap_or(0)
        .max(PULL_REQUEST_STATUS_HEADER.width());
    let branch_preferred = rows
        .iter()
        .map(|row| row.branch.width())
        .max()
        .unwrap_or(0)
        .max(PULL_REQUEST_BRANCH_HEADER.width());
    let title_preferred = rows
        .iter()
        .map(|row| row.title.width())
        .max()
        .unwrap_or(0)
        .max(PULL_REQUEST_TITLE_HEADER.width());
    let fixed_width = 1 + number + 2 + status + 2 + 2;
    let branch_title_width = usize::from(area_width).saturating_sub(fixed_width);
    let branch_title_capacity = if branch_title_width >= branch_preferred + title_preferred {
        BranchTitleCapacity::Preferred
    } else if branch_title_width > PULL_REQUEST_MIN_TITLE_WIDTH {
        BranchTitleCapacity::ReserveTitle
    } else {
        BranchTitleCapacity::BranchOnly
    };
    let (branch, title) = match branch_title_capacity {
        BranchTitleCapacity::Preferred => (branch_preferred, title_preferred),
        BranchTitleCapacity::ReserveTitle => {
            let branch = branch_preferred.min(branch_title_width - PULL_REQUEST_MIN_TITLE_WIDTH);
            (branch, branch_title_width.saturating_sub(branch))
        },
        BranchTitleCapacity::BranchOnly => {
            let branch = branch_preferred.min(branch_title_width);
            (branch, branch_title_width.saturating_sub(branch))
        },
    };
    PullRequestColWidths {
        number,
        status,
        branch,
        title,
    }
}

fn column_header_style(section_focus: SectionFocus) -> Style {
    let style = Style::default().fg(theme_roles::column_header_color());
    match section_focus {
        SectionFocus::Focused => style.add_modifier(Modifier::BOLD),
        SectionFocus::Unfocused => style,
    }
}

fn render_pull_request_header(
    lines: &mut Vec<Line<'static>>,
    widths: &PullRequestColWidths,
    section_focus: SectionFocus,
) {
    let style = column_header_style(section_focus);
    let text = format!(
        " {:<number$}  {:<status$}  {:<branch$}  {}",
        fit_text(PULL_REQUEST_NUMBER_HEADER, widths.number),
        fit_text(PULL_REQUEST_STATUS_HEADER, widths.status),
        fit_text(PULL_REQUEST_BRANCH_HEADER, widths.branch),
        fit_text(PULL_REQUEST_TITLE_HEADER, widths.title),
        number = widths.number,
        status = widths.status,
        branch = widths.branch,
    );
    lines.push(Line::from(Span::styled(text, style)));
}

fn pull_request_row_line(
    row: &PullRequestRow,
    widths: &PullRequestColWidths,
    selection: PaneSelectionState,
    animation_elapsed: Duration,
    mode: ColorMode,
) -> Line<'static> {
    let style = selection.patch(Style::default().fg(inactive_title_color()), mode);
    match row.polling {
        PullRequestPolling::Active => {},
        PullRequestPolling::Idle => {
            let state = pull_request_state_text(row, animation_elapsed);
            let text = format!(
                " {:<number$}  {:<status$}  {:<branch$}  {}",
                fit_text(&format!("#{}", row.number), widths.number),
                fit_text(&state, widths.status),
                fit_text(&row.branch, widths.branch),
                fit_text(&row.title, widths.title),
                number = widths.number,
                status = widths.status,
                branch = widths.branch,
            );
            return Line::from(Span::styled(text, style));
        },
    }

    let spinner = ACTIVITY_SPINNER.frame_at(animation_elapsed);
    let label_width = widths.status.saturating_sub(spinner.width() + 1);
    let state_label = fit_text(row.state_label, label_width);
    let state_text = format!("{state_label} {spinner}");
    let state_padding = " ".repeat(widths.status.saturating_sub(state_text.width()));
    Line::from(vec![
        Span::styled(
            format!(
                " {:<number$}  {} ",
                fit_text(&format!("#{}", row.number), widths.number),
                state_label,
                number = widths.number,
            ),
            style,
        ),
        Span::styled(
            spinner.to_string(),
            selection.patch(Style::default().fg(accent_color()), mode),
        ),
        Span::styled(
            format!(
                "{state_padding}  {:<branch$}  {}",
                fit_text(&row.branch, widths.branch),
                fit_text(&row.title, widths.title),
                branch = widths.branch,
            ),
            style,
        ),
    ])
}

fn pull_request_state_text(row: &PullRequestRow, animation_elapsed: Duration) -> String {
    match row.polling {
        PullRequestPolling::Active => format!(
            "{} {}",
            row.state_label,
            ACTIVITY_SPINNER.frame_at(animation_elapsed)
        ),
        PullRequestPolling::Idle => row.state_label.to_string(),
    }
}

fn fit_text(text: &str, max_width: usize) -> Cow<'_, str> {
    if text.width() <= max_width {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(render::truncate_with_ellipsis(
            text,
            max_width,
            FIT_TEXT_ELLIPSIS,
        ))
    }
}

fn append_worktrees_section(
    accum: &mut SectionAccum<'_>,
    ctx: &GitRenderCtx<'_>,
    flat_len: usize,
    pull_requests_len: usize,
    remotes_len: usize,
    current_section: GitSectionSelection,
    layout: &SyncColLayout,
) {
    let mode = ctx.styles.chrome.color_mode;
    if ctx.data.worktrees.is_empty() {
        return;
    }
    let section_focus = SectionFocus::from(matches!(
        current_section,
        GitSectionSelection::Focused(Section::Worktree(_))
    ));
    let cursor = match current_section {
        GitSectionSelection::Focused(Section::Worktree(i)) => Some(i),
        _ => None,
    };
    let title = section_title_text("Worktrees", ctx.data.worktrees.len(), cursor);
    accum.lines.push(Line::from(Span::raw(String::new())));
    accum.section_rules.push(SectionRule {
        inner_y: accum.lines.len(),
        title,
        section_focus,
    });
    accum.lines.push(Line::from(Span::raw(String::new())));
    render_worktree_header(accum.lines, layout, section_focus);
    let active = matches!(ctx.focus, PaneFocusState::Active);
    for (i, wt) in ctx.data.worktrees.iter().enumerate() {
        let row_index = ctx.row_offset + flat_len + pull_requests_len + remotes_len + i;
        accum.row_spans.push(VisualRowSpan {
            start_y: accum.lines.len(),
            height:  1,
        });
        if active && row_index == ctx.pane.pos() {
            *accum.focused_output_line = accum.lines.len();
        }
        let selection = tui_pane::selection_state(ctx.pane, row_index, ctx.focus);
        accum.lines.push(
            worktree_row_line(wt, layout, selection, mode)
                .style(theme_roles::selection_style(selection, mode)),
        );
    }
}

fn section_title_text(label: &str, len: usize, cursor: Option<usize>) -> String {
    format!("{label} {}", PaneTitleCount::Single { len, cursor }.body())
}

/// Report each section rule, full pane width so the grid pass tees it into
/// the side borders — and in the same pass gives it the pane's own border
/// shade, so a focused pane stays yellow end to end.
fn push_section_overlays(
    section_rules: &[SectionRule],
    scroll_y: u16,
    outer_area: Rect,
    inner_area: Rect,
    chrome: &mut PaneFrameChrome,
) {
    // Without a list row there is no entry to name.
    if inner_area.height == 0 {
        return;
    }
    for (index, rule) in section_rules.iter().enumerate() {
        let relative_y = u16::try_from(rule.inner_y).unwrap_or(u16::MAX);
        let title_style = match rule.section_focus {
            SectionFocus::Focused => Style::default()
                .fg(title_color())
                .add_modifier(Modifier::BOLD),
            SectionFocus::Unfocused => Style::default().fg(inactive_title_color()),
        };
        let abs_y = if relative_y < scroll_y {
            if section_rules
                .get(index + 1)
                .is_some_and(|next| next.inner_y <= usize::from(scroll_y))
            {
                continue;
            }
            if inner_area.height <= 2 {
                // Keep the one or two list rows for entries. Use the free divider above the list.
                if let Some(divider) = chrome
                    .rules
                    .iter()
                    .find(|rule| rule.height == 1 && rule.bottom() == inner_area.y)
                    && !chrome
                        .labels
                        .iter()
                        .any(|label| label.area.intersects(*divider))
                {
                    chrome.labels.push(rule.label(
                        Rect::new(inner_area.x, divider.y, inner_area.width, 1),
                        title_style,
                    ));
                }
                continue;
            }
            inner_area.y
        } else {
            inner_area.y.saturating_add(relative_y - scroll_y)
        };
        if abs_y < inner_area.y || abs_y >= inner_area.y.saturating_add(inner_area.height) {
            continue;
        }
        // The first content row sits under the top border or under the description
        // divider, so the section names itself in text there and draws no second rule.
        if abs_y == inner_area.y {
            let width = outer_area.width.saturating_sub(2);
            chrome.labels.push(rule.label(
                Rect::new(outer_area.x.saturating_add(1), abs_y, width, 1),
                title_style,
            ));
            continue;
        }
        let rule_area = Rect {
            x:      outer_area.x,
            y:      abs_y,
            width:  outer_area.width,
            height: 1,
        };
        chrome.rules.push(rule_area);
        let inner_width = rule_area.width.saturating_sub(2);
        let title = section_title_with_count(&rule.title, usize::from(inner_width));
        if inner_width > 0 && title.width() == usize::from(inner_width) {
            chrome.labels.push(PaneFrameLabel {
                area:  Rect::new(rule_area.x + 1, rule_area.y, inner_width, 1),
                text:  title,
                style: title_style,
            });
            continue;
        }
        chrome.labels.extend(tui_pane::rule_title_label(
            rule_area,
            RuleTitle {
                text:  &title,
                style: title_style,
            },
            None,
        ));
    }
}

fn section_title_with_count(title: &str, width: usize) -> String {
    let Some((word, count)) = title.rsplit_once(" (") else {
        return render::truncate_with_ellipsis(title, width, "…");
    };
    if title.width() <= width {
        return title.to_string();
    }
    let total = count.rsplit(" of ").next().unwrap_or(count);
    let compact = format!("{word} ({total}");
    if compact.width() <= width {
        return compact;
    }
    if word.width() <= width {
        return word.to_string();
    }
    render::truncate_with_ellipsis(word, width, "…")
}

struct RenderFlatArgs<'a> {
    data:        &'a GitData,
    fields:      &'a [DetailField],
    pane:        &'a Viewport,
    focus:       PaneFocusState,
    styles:      &'a RenderStyles,
    area_width:  u16,
    area_height: u16,
    label_width: usize,
    row_offset:  usize,
}

/// Add the local branch marker to the field value.
fn build_field_value(data: &GitData, field: DetailField) -> String {
    let raw = field.git_value(data);
    match field {
        DetailField::Head
            if matches!(&data.remotes, RemoteRows::Listed(rows) if rows.is_empty())
                && !raw.is_empty()
                && !matches!(data.checkout, GitCheckout::UnreadableHead) =>
        {
            format!("{raw} ({GIT_LOCAL} local)")
        },
        DetailField::RateLimitCore | DetailField::RateLimitGraphQl
            if matches!(
                data.github_status,
                AvailabilityStatus::Unauthenticated | AvailabilityStatus::NotInstalled
            ) =>
        {
            let hint = DetailField::GithubStatus.git_value(data);
            match raw.as_str() {
                "" => format!("({hint})"),
                _ => format!("{raw} ({hint})"),
            }
        },
        _ => raw,
    }
}

/// A value's semantic style; rendering never infers an error from text.
enum GitValueStyle {
    Plain,
    Error,
    Warning,
    Success,
    Inactive,
    Broken,
}

impl GitValueStyle {
    fn style(self) -> Style {
        match self {
            Self::Plain => Style::default(),
            Self::Error => Style::default().fg(error_color()),
            Self::Warning => Style::default().fg(warning_color()),
            Self::Success => Style::default().fg(success_color()),
            Self::Inactive => Style::default().fg(inactive_border_color()),
            Self::Broken => Style::default().fg(on_error_color()).bg(error_color()),
        }
    }
}

fn field_value_style(data: &GitData, field: DetailField) -> Style {
    let role = match field {
        field if data.failed_reads.field_health(field) == GitReadHealth::Unreadable => {
            GitValueStyle::Error
        },
        DetailField::WorktreeError => GitValueStyle::Broken,
        DetailField::Head if data.checkout.head_read_health() == GitReadHealth::Unreadable => {
            GitValueStyle::Error
        },
        DetailField::GitStatus if matches!(data.status, Some(GitStatus::Unreadable)) => {
            GitValueStyle::Error
        },
        DetailField::VsLocal => match data.vs_local {
            GitProbe::Probed(Comparison::Unreadable) => GitValueStyle::Error,
            GitProbe::Probed(Comparison::Counted(AheadBehind {
                ahead: 0,
                behind: 0,
            })) => GitValueStyle::Success,
            GitProbe::Awaiting | GitProbe::Probed(Comparison::NotCompared) => {
                GitValueStyle::Inactive
            },
            GitProbe::Probed(Comparison::Counted(_)) => GitValueStyle::Plain,
        },
        DetailField::Inception
            if matches!(data.inception, FirstCommit::Probed(CommitDate::Unreadable)) =>
        {
            GitValueStyle::Error
        },
        DetailField::LastCommit
            if matches!(data.last_commit, GitProbe::Probed(CommitDate::Unreadable)) =>
        {
            GitValueStyle::Error
        },
        DetailField::Bisect
            if matches!(
                data.bisect,
                Some(crate::project::BisectProgress::Unreadable)
            ) =>
        {
            GitValueStyle::Error
        },
        DetailField::Pinned
            if data.submodule_ctx.as_ref().is_some_and(|context| {
                matches!(context.pinned_commit, PinnedCommit::Unreadable)
            }) =>
        {
            GitValueStyle::Error
        },
        DetailField::RemotesUnreadable => GitValueStyle::Error,
        DetailField::GithubStatus | DetailField::RateLimitCore | DetailField::RateLimitGraphQl => {
            match data.github_status {
                AvailabilityStatus::Unauthenticated | AvailabilityStatus::NotInstalled => {
                    GitValueStyle::Warning
                },
                AvailabilityStatus::Unreachable | AvailabilityStatus::RateLimited => {
                    GitValueStyle::Error
                },
                AvailabilityStatus::Reachable => GitValueStyle::Plain,
            }
        },
        DetailField::Stars if panes::github_stars_is_unreachable_placeholder(data) => {
            GitValueStyle::Warning
        },
        DetailField::Worktrees
        | DetailField::DeletedWorktrees
        | DetailField::Path
        | DetailField::Targets
        | DetailField::Disk
        | DetailField::Tracks
        | DetailField::Pinned
        | DetailField::DiskTarget
        | DetailField::DiskNonTarget
        | DetailField::DiskOutOfTreeTarget
        | DetailField::Lint
        | DetailField::Ci
        | DetailField::Head
        | DetailField::Bisect
        | DetailField::GitStatus
        | DetailField::Stars
        | DetailField::Inception
        | DetailField::LastCommit
        | DetailField::LastFetched
        | DetailField::Version
        | DetailField::Edition
        | DetailField::License
        | DetailField::Homepage
        | DetailField::Repository => GitValueStyle::Plain,
    };
    role.style()
}

fn flat_field_label_width(area_width: u16, label_width: usize, label_only: bool) -> usize {
    if label_only {
        usize::from(area_width).saturating_sub(1)
    } else if wraps_field_value(area_width, label_width) {
        label_width
    } else {
        label_width.min(usize::from(area_width).saturating_sub(3) / 2)
    }
}

/// Keep compact rows below the width needed for a whole field label.
fn wraps_field_value(area_width: u16, label_width: usize) -> bool {
    let width = usize::from(area_width);
    width <= support::NARROW_FIELD_INNER_WIDTH && width >= label_width + 3
}

fn render_flat_fields(
    accum: &mut SectionAccum<'_>,
    current_section: GitSectionSelection,
    args: &RenderFlatArgs<'_>,
) {
    for (i, field) in args.fields.iter().enumerate() {
        let label_width = label_width_for_field(args, *field);
        let row_index = args.row_offset + i;
        let lines = flat_field_lines(args, *field, row_index, label_width);
        accum.row_spans.push(VisualRowSpan {
            start_y: accum.lines.len(),
            height:  lines.len(),
        });
        if matches!(current_section, GitSectionSelection::Focused(Section::Flat(index)) if index == i)
        {
            *accum.focused_output_line = accum.lines.len();
        }
        accum.lines.extend(lines);
    }
}

/// The GitHub status message, wrapped onto more rows instead of cut.
fn github_status_lines(args: &RenderFlatArgs<'_>, row_index: usize) -> Vec<Line<'static>> {
    let selection = tui_pane::selection_state(args.pane, row_index, args.focus);
    let overlay = theme_roles::selection_style(selection, args.styles.chrome.color_mode);
    let value = DetailField::GithubStatus.git_value(args.data);
    let style = field_value_style(args.data, DetailField::GithubStatus).patch(overlay);
    message_rows(&value, args.area_width)
        .into_iter()
        .map(|row| Line::from(Span::styled(format!(" {row}"), style)).style(overlay))
        .collect()
}

/// A message split on words to the inner width less one cell on each side.
fn message_rows(message: &str, area_width: u16) -> Vec<String> {
    support::word_wrap(message, usize::from(area_width).saturating_sub(2))
}

fn label_width_for_field(args: &RenderFlatArgs<'_>, field: DetailField) -> usize {
    git_field_label_width(
        args.data,
        field,
        Rect::new(0, 0, args.area_width, args.area_height),
        args.label_width,
    )
}

fn git_field_label_width(
    data: &GitData,
    field: DetailField,
    area: Rect,
    label_width: usize,
) -> usize {
    let width = usize::from(area.width);
    let desired = if width <= support::NARROW_FIELD_INNER_WIDTH
        && matches!(
            field,
            DetailField::RateLimitCore | DetailField::RateLimitGraphQl
        ) {
        git_label_width(&[DetailField::RateLimitCore, DetailField::RateLimitGraphQl])
    } else if area.height < 2 {
        field.label().width()
    } else {
        label_width
    };
    if field == DetailField::Head && width <= support::NARROW_FIELD_INNER_WIDTH {
        let value_width = build_field_value(data, field).width();
        if field.label().width() + value_width + 3 <= width {
            return desired
                .min(width - value_width - 3)
                .max(field.label().width());
        }
    }
    if width >= field.label().width() + 2 && width > *SPLIT_ROW_MIN_INNER_WIDTH {
        desired
            .min(width.saturating_sub(2))
            .max(field.label().width())
    } else if width == field.label().width() + 1 && width > *SPLIT_ROW_MIN_INNER_WIDTH {
        field.label().width()
    } else {
        flat_field_label_width(area.width, label_width, width < *SPLIT_ROW_MIN_INNER_WIDTH)
    }
}

/// Keep a whole label when its value needs a separate page.
fn field_uses_value_row(args: &RenderFlatArgs<'_>, label_width: usize) -> bool {
    let width = usize::from(args.area_width);
    width > *SPLIT_ROW_MIN_INNER_WIDTH
        && width <= support::NARROW_FIELD_INNER_WIDTH
        && label_width < width
        && (args.area_height > 1 || label_width + 1 >= width)
}

fn git_field_value_width(field: DetailField, area: Rect, label_width: usize) -> usize {
    let width = usize::from(area.width);
    let compact_prefix = width > *SPLIT_ROW_MIN_INNER_WIDTH && field.label().width() + 1 == width;
    let one_row = area.height < 2
        && width <= support::NARROW_FIELD_INNER_WIDTH
        && width > *SPLIT_ROW_MIN_INNER_WIDTH;
    let padding = if compact_prefix {
        1
    } else if one_row {
        2
    } else {
        3
    };
    width.saturating_sub(padding + label_width)
}

fn flat_field_lines(
    args: &RenderFlatArgs<'_>,
    field: DetailField,
    row_index: usize,
    label_width: usize,
) -> Vec<Line<'static>> {
    let mode = args.styles.chrome.color_mode;
    if field == DetailField::GithubStatus {
        return github_status_lines(args, row_index);
    }
    let value = build_field_value(args.data, field);
    let compact_prefix = usize::from(args.area_width) > *SPLIT_ROW_MIN_INNER_WIDTH
        && field.label().width() + 1 == usize::from(args.area_width);
    let available = git_field_value_width(
        field,
        Rect::new(0, 0, args.area_width, args.area_height),
        label_width,
    );
    let label = fit_text(field.label(), label_width);
    let selection = tui_pane::selection_state(args.pane, row_index, args.focus);
    let overlay = theme_roles::selection_style(selection, mode);
    let label_style = args.styles.readonly_label.patch(overlay);
    if usize::from(args.area_width) < *SPLIT_ROW_MIN_INNER_WIDTH {
        return vec![Line::from(Span::styled(format!(" {label}"), label_style)).style(overlay)];
    }
    let is_rate_limit_row = matches!(
        field,
        DetailField::RateLimitCore | DetailField::RateLimitGraphQl
    );
    let prefix = if compact_prefix {
        format!("{label} ")
    } else {
        format!(" {label:<label_width$} ")
    };
    let wraps = matches!(field, DetailField::WorktreeError | DetailField::Bisect);
    let (value, rate_value_row) = if is_rate_limit_row {
        match fit_rate_limit_value(
            args.data,
            field,
            value,
            available,
            usize::from(args.area_width).saturating_sub(2),
        ) {
            RateLimitValue::Inline(value) => (value, false),
            RateLimitValue::Stacked(value) => (value, true),
        }
    } else {
        (value, false)
    };
    let separate_value = rate_value_row
        || (!is_rate_limit_row
            && field_uses_value_row(args, label_width)
            && value.width() > usize::from(args.area_width).saturating_sub(1 + prefix.width()));
    let value_style = field_value_style(args.data, field).patch(overlay);
    let mut lines = if separate_value {
        let fitted = fit_field_value(
            field,
            &value,
            usize::from(args.area_width).saturating_sub(2),
        );
        vec![
            Line::from(Span::styled(prefix.trim_end().to_string(), label_style)),
            Line::from(Span::styled(format!(" {fitted}"), value_style)),
        ]
    } else if wraps && !value.is_empty() && available > 0 && value.width() > available {
        wrapped_field_lines(&prefix, &value, available, label_style, value_style)
    } else {
        let value = if wraps || value.width() <= available {
            value
        } else {
            fit_field_value(field, &value, available)
        };
        vec![Line::from(vec![
            Span::styled(prefix, label_style),
            Span::styled(value, value_style),
        ])]
    };
    for line in &mut lines {
        if is_rate_limit_row && args.data.github_status == AvailabilityStatus::Reachable {
            let reset_style =
                selection.patch(Style::default().fg(tui_pane::secondary_text_color()), mode);
            style_rate_limit_reset(line, reset_style);
        }
        line.style = line.style.patch(overlay);
    }
    lines
}

fn wrapped_field_lines(
    prefix: &str,
    value: &str,
    width: usize,
    label_style: Style,
    value_style: Style,
) -> Vec<Line<'static>> {
    let prefix_len = prefix.width();
    support::word_wrap(value, width)
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let prefix_span = if index == 0 {
                Span::styled(prefix.to_string(), label_style)
            } else {
                Span::raw(" ".repeat(prefix_len))
            };
            Line::from(vec![prefix_span, Span::styled(chunk, value_style)])
        })
        .collect()
}

fn fit_field_value(field: DetailField, value: &str, width: usize) -> String {
    match field {
        DetailField::VsLocal => fit_ahead_behind_value(value, width),
        DetailField::Inception | DetailField::LastCommit | DetailField::LastFetched => {
            fit_date_value(value, width)
        },
        _ => fit_text(value, width).into_owned(),
    }
}

/// Fit an Ahead/Behind value. The counts stay whole, and the words after
/// them take every free cell before the cut.
fn fit_ahead_behind_value(value: &str, width: usize) -> String {
    let counts_end = value.find(char::is_alphabetic).unwrap_or(value.len());
    if value[..counts_end].trim_end().width() < width {
        fit_text(value, width).into_owned()
    } else {
        pane_data::fit_sync_text(value, width)
    }
}

/// Fit a `YYYY-MM-DD HH:MM` value: drop the time, then the century.
fn fit_date_value(value: &str, width: usize) -> String {
    let date = value.split_once(' ').map_or(value, |(date, _)| date);
    if value.width() <= width || !is_calendar_date(date) {
        return fit_text(value, width).into_owned();
    }
    if date.len() <= width {
        return date.to_string();
    }
    let short = &date[GIT_DATE_CENTURY_DIGITS..];
    if short.len() <= width {
        short.to_string()
    } else {
        fit_text(value, width).into_owned()
    }
}

/// Whether `text` has the `YYYY-MM-DD` form of [`GIT_DATE_PATTERN`].
fn is_calendar_date(text: &str) -> bool {
    text.len() == GIT_DATE_PATTERN.len()
        && text
            .bytes()
            .zip(GIT_DATE_PATTERN.bytes())
            .all(|(byte, pattern)| match pattern {
                b'0' => byte.is_ascii_digit(),
                _ => byte == pattern,
            })
}

fn style_rate_limit_reset(line: &mut Line<'static>, reset_style: Style) {
    for span in std::mem::take(&mut line.spans) {
        if let Some(index) = span.content.find(" resets ") {
            let (base, reset) = span.content.split_at(index);
            line.spans.push(Span::styled(base.to_string(), span.style));
            line.spans
                .push(Span::styled(reset.to_string(), reset_style));
        } else {
            line.spans.push(span);
        }
    }
}

enum RateLimitValue {
    Inline(String),
    Stacked(String),
}

fn fit_rate_limit_value(
    data: &GitData,
    field: DetailField,
    mut value: String,
    inline_width: usize,
    stacked_width: usize,
) -> RateLimitValue {
    let observation = match field {
        DetailField::RateLimitCore => data.rate_limit_core,
        DetailField::RateLimitGraphQl => data.rate_limit_graphql,
        _ => return RateLimitValue::Inline(value),
    };
    let QuotaObservation::Observed(quota) = observation else {
        return RateLimitValue::Inline(value);
    };
    let base = format!("{}/{}", quota.remaining, quota.limit);
    let mut required_width = value.width();
    if quota.used > 0
        && let Some(reset_at) = quota.reset_at
    {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let seconds = reset_at.saturating_sub(now);
        if seconds > 0 {
            let suffix = if matches!(data.github_status, AvailabilityStatus::Unauthenticated) {
                format!(" ({})", DetailField::GithubStatus.git_value(data))
            } else {
                String::new()
            };
            let whole_minutes = seconds - seconds % SECONDS_PER_MINUTE;
            let widest = format!(
                "{base} resets {}{suffix}",
                tui_pane::format_progressive(whole_minutes.saturating_add(SECONDS_PER_MINUTE - 1)),
            );
            if widest.width() <= inline_width {
                return RateLimitValue::Inline(value);
            }
            let precision = if seconds < SECONDS_PER_MINUTE {
                seconds
            } else {
                whole_minutes
            };
            value = format!(
                "{base} resets {}{suffix}",
                tui_pane::format_progressive(precision)
            );
            required_width = if seconds < SECONDS_PER_MINUTE {
                widest.width()
            } else {
                value.width()
            };
        }
    }
    if required_width > stacked_width {
        value = if base.width() <= stacked_width {
            base
        } else {
            quota.remaining.to_string()
        };
        required_width = value.width();
    }
    if required_width <= inline_width {
        RateLimitValue::Inline(value)
    } else {
        RateLimitValue::Stacked(value)
    }
}

// `SyncColLayout` shares trailing column widths between Remotes and Worktrees.

// `SyncColLayout` supplies shared Branch/Tracked/Sync widths to `render_remote_header` and
// `render_worktree_header`, aligning both sections vertically.

/// Select the leading columns that fit before Branch, Tracked and Sync.
#[derive(Clone, Copy)]
enum SyncTableMode {
    Compact,
    Full,
}

const PREFERRED_REMOTE_NAME_FLOOR: usize = 4;

/// Select all table columns or a smaller set.
#[derive(Clone, Copy)]
enum SyncColumns {
    All,
    Reduced(ReducedSyncColumns),
}

/// Select the columns that remain when all headers do not fit.
#[derive(Clone, Copy)]
enum ReducedSyncColumns {
    WithoutTracked,
    PrimaryAndSync,
    Primary,
}

impl SyncColumns {
    fn for_width(lead_header: usize, budget: usize) -> Self {
        if budget
            >= 1 + lead_header
                + BRANCH_HEADER.width()
                + TRACKED_HEADER.width()
                + SYNC_HEADER.width()
                + 3
        {
            Self::All
        } else if budget >= 1 + lead_header + BRANCH_HEADER.width() + SYNC_HEADER.width() + 2 {
            Self::Reduced(ReducedSyncColumns::WithoutTracked)
        } else if budget
            > 1 + BRANCH_HEADER.width().max(REMOTES_NAME_HEADER.width()) + SYNC_HEADER.width()
        {
            Self::Reduced(ReducedSyncColumns::PrimaryAndSync)
        } else {
            Self::Reduced(ReducedSyncColumns::Primary)
        }
    }
}

#[derive(Clone, Copy)]
enum SyncTableKind {
    Remote,
    Worktree,
}

struct SyncColLayout {
    columns:       SyncColumns,
    available:     usize,
    mode:          SyncTableMode,
    remote_name:   usize,
    remote_url:    usize,
    worktree_name: usize,
    /// Display column where the Branch column starts in both tables.
    lead:          usize,
    branch:        usize,
    tracked:       usize,
    sync:          usize,
}

fn remote_col_layout(data: &GitData, available: usize) -> SyncColLayout {
    sync_col_layout(data.remotes.listed(), &data.worktrees, available)
}

/// The worktree's own checked-out branch — the source side of its delta.
fn worktree_branch_text(wt: &WorktreeInfo) -> &str { wt.branch.as_deref().unwrap_or("-") }

/// What the worktree is measured against (the primary's branch), or the
/// no-comparison rune for the primary entry itself.
fn worktree_tracked_text(wt: &WorktreeInfo) -> &str {
    wt.tracked.as_deref().unwrap_or(NO_REMOTE_SYNC)
}

fn sync_col_layout(
    remotes: &[RemoteRow],
    worktrees: &[WorktreeInfo],
    available: usize,
) -> SyncColLayout {
    let lead_header = remote_lead_or(remotes, REMOTES_NAME_HEADER.width())
        .max(worktree_lead_or(worktrees, WORKTREES_NAME_HEADER.width()));
    let budget = available.saturating_sub(1);
    let columns = SyncColumns::for_width(lead_header, budget);
    if let SyncColumns::Reduced(columns) = columns {
        return reduced_sync_col_layout(remotes, worktrees, columns, lead_header, budget);
    }
    let mut remote_name = remotes
        .iter()
        .map(|r| r.name.width())
        .max()
        .unwrap_or(0)
        .max(REMOTES_NAME_HEADER.width());
    let remote_url = remotes
        .iter()
        .map(|r| r.display_url.width())
        .max()
        .unwrap_or(0)
        .max(REMOTES_URL_HEADER.width());
    let worktree_name = worktrees
        .iter()
        .map(|w| w.name.width())
        .max()
        .unwrap_or(0)
        .max(WORKTREES_NAME_HEADER.width());

    let values = sync_value_widths(remotes, worktrees);
    let branch = values.0.max(BRANCH_HEADER.width());
    let tracked = values.1.max(TRACKED_HEADER.width());
    let sync = values.2.max(SYNC_HEADER.width());
    let full_lead = available.saturating_sub(1 + branch + tracked + sync + 4);
    let remote_name_floor = full_lead
        .saturating_sub(1 + REMOTE_ICON_COL + 4 + *MIN_FITTED_TEXT_WIDTH)
        .clamp(
            *MIN_FITTED_TEXT_WIDTH,
            PREFERRED_REMOTE_NAME_FLOOR.max(REMOTES_NAME_HEADER.width()),
        );
    let remote_fixed_floor = 1 + REMOTE_ICON_COL + *MIN_FITTED_TEXT_WIDTH + 4;
    let min_url = if available < remote_fixed_floor + *MIN_FITTED_TEXT_WIDTH {
        MIN_FLEX_COL
    } else {
        *MIN_FITTED_TEXT_WIDTH
    };
    let min_lead = remote_lead_or(remotes, remote_fixed_floor + min_url)
        .max(worktree_lead_or(worktrees, 3 + *MIN_FITTED_TEXT_WIDTH));
    let mode = if available >= 4 * *MIN_FITTED_TEXT_WIDTH + 4
        && min_lead + branch + tracked + sync + 4 > available.saturating_sub(1)
    {
        SyncTableMode::Compact
    } else {
        SyncTableMode::Full
    };
    let budget = available.saturating_sub(1);
    let natural_lead = if matches!(mode, SyncTableMode::Compact) {
        remote_lead_or(remotes, remote_name + 2).max(worktree_lead_or(worktrees, worktree_name + 2))
    } else {
        remote_lead_or(remotes, 1 + REMOTE_ICON_COL + remote_name + 4 + remote_url)
            .max(worktree_lead_or(worktrees, 3 + worktree_name))
    };
    let min_lead = if matches!(mode, SyncTableMode::Compact) {
        lead_header + 2
    } else {
        min_lead
    };
    if matches!(mode, SyncTableMode::Full) && natural_lead + branch + tracked + sync + 4 > budget {
        remote_name = remote_name.min(remote_name_floor);
    }
    let layout = SyncColLayout {
        columns,
        available: budget,
        mode,
        remote_name,
        remote_url,
        worktree_name,
        lead: min_lead.min(natural_lead),
        branch,
        tracked,
        sync,
    };
    layout.fitted(values, natural_lead)
}

fn reduced_sync_col_layout(
    remotes: &[RemoteRow],
    worktrees: &[WorktreeInfo],
    columns: ReducedSyncColumns,
    lead_header: usize,
    budget: usize,
) -> SyncColLayout {
    let mut layout = SyncColLayout::reduced(columns, lead_header, budget);
    let reserved = match columns {
        ReducedSyncColumns::WithoutTracked => 3 + lead_header + BRANCH_HEADER.width(),
        ReducedSyncColumns::PrimaryAndSync => {
            let primary = remotes
                .iter()
                .map(|remote| remote.name.width().max(REMOTES_NAME_HEADER.width()))
                .chain(worktrees.iter().map(|worktree| {
                    worktree_branch_text(worktree)
                        .width()
                        .max(BRANCH_HEADER.width())
                }))
                .max()
                .unwrap_or(lead_header);
            2 + primary.min(budget.saturating_sub(2 + SYNC_HEADER.width()))
        },
        ReducedSyncColumns::Primary => budget,
    };
    layout.sync = sync_value_widths(remotes, worktrees)
        .2
        .max(SYNC_HEADER.width())
        .min(budget.saturating_sub(reserved).max(SYNC_HEADER.width()));
    layout
}

impl SyncColLayout {
    fn reduced(columns: ReducedSyncColumns, lead: usize, available: usize) -> Self {
        Self {
            available,
            columns: SyncColumns::Reduced(columns),
            mode: SyncTableMode::Compact,
            remote_name: 0,
            remote_url: MIN_FLEX_COL,
            worktree_name: 0,
            lead,
            branch: BRANCH_HEADER.width(),
            tracked: 0,
            sync: SYNC_HEADER.width(),
        }
    }

    fn fitted(mut self, values: (usize, usize, usize), natural_lead: usize) -> Self {
        fit_sync_trio(&mut self, values);
        let gaps = 2 * self.column_gap();
        self.lead = self
            .available
            .saturating_sub(self.branch + self.tracked + self.sync + gaps)
            .clamp(self.lead, natural_lead.max(self.lead));
        if matches!(self.mode, SyncTableMode::Compact) {
            self.remote_name = self.remote_name.min(self.lead.saturating_sub(2));
            self.remote_url = 0;
            self.worktree_name = self.worktree_name.min(self.lead.saturating_sub(2));
        } else {
            self.remote_url = self.remote_url.min(
                self.lead
                    .saturating_sub(1 + REMOTE_ICON_COL + self.remote_name + 4),
            );
            self.worktree_name = self.worktree_name.min(self.lead.saturating_sub(3));
        }
        self
    }

    const fn column_gap(&self) -> usize {
        match self.mode {
            SyncTableMode::Compact => 1,
            SyncTableMode::Full => 2,
        }
    }
}

fn sync_value_widths(remotes: &[RemoteRow], worktrees: &[WorktreeInfo]) -> (usize, usize, usize) {
    let branch = remotes
        .iter()
        .map(|r| r.branch.width())
        .chain(worktrees.iter().map(|w| worktree_branch_text(w).width()))
        .max()
        .unwrap_or(0);
    let tracked = remotes
        .iter()
        .map(|r| r.tracked_text().width())
        .chain(worktrees.iter().map(|w| worktree_tracked_text(w).width()))
        .max()
        .unwrap_or(0);
    let sync = remotes
        .iter()
        .map(|r| r.status_text().width())
        .chain(
            worktrees
                .iter()
                .map(|w| panes::format_ahead_behind(w.ahead_behind).width()),
        )
        .max()
        .unwrap_or(0);
    (branch, tracked, sync)
}

fn fit_sync_trio(layout: &mut SyncColLayout, values: (usize, usize, usize)) {
    let mut excess =
        (layout.lead + layout.branch + layout.tracked + layout.sync + 2 * layout.column_gap())
            .saturating_sub(layout.available);
    // Take spare header cells before cutting the Branch or Tracked labels.
    while excess > 0 {
        let spare = [
            (layout.branch, "Branch".width()),
            (layout.tracked, "Tracked".width()),
            (layout.sync, "Sync".width()),
        ];
        let Some((index, _)) = spare
            .iter()
            .enumerate()
            .filter(|(_, (width, header))| width > header)
            .max_by_key(|(_, (width, _))| *width)
        else {
            break;
        };
        match index {
            0 => layout.branch -= 1,
            1 => layout.tracked -= 1,
            _ => layout.sync -= 1,
        }
        excess -= 1;
    }
    let sync_padding = excess.min(
        layout
            .sync
            .saturating_sub(values.2.max(*MIN_FITTED_TEXT_WIDTH)),
    );
    layout.sync -= sync_padding;
    excess -= sync_padding;
    if excess > 0 {
        for (width, value) in [
            (&mut layout.tracked, values.1),
            (&mut layout.branch, values.0),
            (&mut layout.sync, values.2),
        ] {
            let cut = excess.min(width.saturating_sub(value.max(*MIN_FITTED_TEXT_WIDTH)));
            *width -= cut;
            excess -= cut;
        }
    }
    while excess > 0
        && (layout.branch > *MIN_FITTED_TEXT_WIDTH || layout.tracked > *MIN_FITTED_TEXT_WIDTH)
    {
        let width = if layout.branch >= layout.tracked {
            &mut layout.branch
        } else {
            &mut layout.tracked
        };
        *width -= 1;
        excess -= 1;
    }
    let cut = excess.min(
        layout
            .sync
            .saturating_sub(values.2.max(*MIN_FITTED_TEXT_WIDTH)),
    );
    layout.sync -= cut;
}

/// `lead` for the Remotes table, or 0 when there are no remotes (so an empty
/// table doesn't inflate the shared layout).
const fn remote_lead_or(remotes: &[RemoteRow], lead: usize) -> usize {
    if remotes.is_empty() { 0 } else { lead }
}

const fn worktree_lead_or(worktrees: &[WorktreeInfo], lead: usize) -> usize {
    if worktrees.is_empty() { 0 } else { lead }
}

/// Format the shared Branch/Tracked/Sync trio. `branch` and `tracked` are
/// left-aligned text; `sync` is right-aligned (numeric ahead/behind).
fn sync_trio(layout: &SyncColLayout, branch: &str, tracked: &str, sync: &str) -> String {
    format!(
        "{}{gap}{}{gap}{}",
        left_column(branch, layout.branch),
        left_column(tracked, layout.tracked),
        right_column(sync, layout.sync),
        gap = " ".repeat(layout.column_gap()),
    )
}

fn left_column(text: &str, width: usize) -> String {
    let text = fit_text(text, width);
    format!("{text}{}", " ".repeat(width.saturating_sub(text.width())))
}

fn right_column(text: &str, width: usize) -> String {
    let text = fit_text(text, width);
    format!("{}{text}", " ".repeat(width.saturating_sub(text.width())))
}

fn fit_table_line(mut line: Line<'static>, width: usize) -> Line<'static> {
    if line.width() <= width {
        return line;
    }
    let mut remaining = width.saturating_sub(1);
    let mut spans = Vec::new();
    for span in line.spans {
        let text = render::truncate_with_ellipsis(&span.content, remaining, "");
        remaining = remaining.saturating_sub(text.width());
        spans.push(Span::styled(text, span.style));
        if remaining == 0 {
            spans.push(Span::styled("…", span.style));
            break;
        }
    }
    line.spans = spans;
    line
}

fn fit_table_sync_text(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let counts = text
        .split_whitespace()
        .filter(|word| !matches!(*word, "ahead" | "behind"))
        .collect::<Vec<_>>()
        .join(" ");
    pane_data::fit_sync_text(&counts, width)
}

fn reduced_sync_text(
    layout: &SyncColLayout,
    columns: ReducedSyncColumns,
    kind: SyncTableKind,
    leading: &str,
    branch: &str,
    sync: &str,
) -> String {
    let primary = match kind {
        SyncTableKind::Remote => leading,
        SyncTableKind::Worktree => branch,
    };
    match columns {
        ReducedSyncColumns::WithoutTracked => {
            let branch_width = layout
                .available
                .saturating_sub(3 + layout.lead + layout.sync);
            format!(
                " {} {} {}",
                left_column(leading, layout.lead),
                left_column(branch, branch_width),
                right_column(&fit_table_sync_text(sync, layout.sync), layout.sync)
            )
        },
        ReducedSyncColumns::PrimaryAndSync => {
            let primary_width = layout.available.saturating_sub(2 + layout.sync);
            format!(
                " {} {}",
                left_column(primary, primary_width),
                right_column(&fit_table_sync_text(sync, layout.sync), layout.sync)
            )
        },
        ReducedSyncColumns::Primary => format!(
            " {}",
            left_column(primary, layout.available.saturating_sub(1))
        ),
    }
}

fn reduced_sync_row(
    text: String,
    layout: &SyncColLayout,
    data_style: Style,
    sync_style: Style,
) -> Line<'static> {
    if matches!(
        layout.columns,
        SyncColumns::Reduced(ReducedSyncColumns::Primary)
    ) {
        return Line::styled(text, data_style);
    }
    let split = text
        .char_indices()
        .rev()
        .nth(layout.sync.saturating_sub(1))
        .map_or(text.len(), |(index, _)| index);
    Line::from(vec![
        Span::styled(text[..split].to_string(), data_style),
        Span::styled(text[split..].to_string(), sync_style),
    ])
}

fn render_remote_header(
    lines: &mut Vec<Line<'static>>,
    layout: &SyncColLayout,
    section_focus: SectionFocus,
) {
    let style = column_header_style(section_focus);
    if let SyncColumns::Reduced(columns) = layout.columns {
        lines.push(Line::styled(
            reduced_sync_text(
                layout,
                columns,
                SyncTableKind::Remote,
                REMOTES_NAME_HEADER,
                BRANCH_HEADER,
                SYNC_HEADER,
            ),
            style,
        ));
        return;
    }
    let name = left_column(
        REMOTES_NAME_HEADER,
        layout.remote_name.max(REMOTES_NAME_HEADER.width()),
    );
    let leading = match layout.mode {
        SyncTableMode::Compact => format!(" {name}"),
        SyncTableMode::Full => format!(
            " {}{name}  {}",
            " ".repeat(REMOTE_ICON_COL),
            left_column(
                REMOTES_URL_HEADER,
                layout.remote_url.max(REMOTES_URL_HEADER.width())
            )
        ),
    };
    let leading = if leading.width() > layout.lead {
        format!(" {REMOTES_NAME_HEADER} {REMOTES_URL_HEADER}")
    } else {
        leading
    };
    let pad = " ".repeat(layout.lead.saturating_sub(leading.width()));
    let trio = sync_trio(layout, BRANCH_HEADER, TRACKED_HEADER, SYNC_HEADER);
    lines.push(fit_table_line(
        Line::from(Span::styled(format!("{leading}{pad}{trio}"), style)),
        layout.available,
    ));
}

fn reduced_remote_row(
    row: &RemoteRow,
    layout: &SyncColLayout,
    columns: ReducedSyncColumns,
    selection: PaneSelectionState,
    mode: ColorMode,
) -> Line<'static> {
    let style = selection.patch(Style::default().fg(inactive_title_color()), mode);
    let sync_style = selection.patch(
        if matches!(row.status, Comparison::Unreadable) {
            GitValueStyle::Error.style()
        } else {
            Style::default().fg(inactive_title_color())
        },
        mode,
    );
    reduced_sync_row(
        reduced_sync_text(
            layout,
            columns,
            SyncTableKind::Remote,
            &row.name,
            &row.branch,
            &row.status_text(),
        ),
        layout,
        style,
        sync_style,
    )
}

fn remote_row_line(
    row: &RemoteRow,
    layout: &SyncColLayout,
    selection: PaneSelectionState,
    mode: ColorMode,
) -> Line<'static> {
    if let SyncColumns::Reduced(columns) = layout.columns {
        return reduced_remote_row(row, layout, columns, selection, mode);
    }
    let icon_cell = match layout.mode {
        SyncTableMode::Compact => String::new(),
        SyncTableMode::Full => format!(
            "{}{}",
            row.icon,
            " ".repeat(REMOTE_ICON_COL.saturating_sub(row.icon.width()))
        ),
    };
    let push_suffix = row
        .push_annotation
        .as_deref()
        .map_or_default(|annotation| format!("  {annotation}"));
    let name = left_column(&row.name, layout.remote_name);
    let leading = match layout.mode {
        SyncTableMode::Compact => name,
        SyncTableMode::Full => format!(
            "{name}  {}",
            left_column(
                &render::cut_path_from_left(&row.display_url, layout.remote_url),
                layout.remote_url
            )
        ),
    };
    let consumed = 1 + icon_cell.width() + leading.width();
    let pad = " ".repeat(layout.lead.saturating_sub(consumed));
    let leading = format!(
        "{leading}{pad}{}{gap}",
        left_column(&row.branch, layout.branch),
        gap = " ".repeat(layout.column_gap())
    );
    let data_style = selection.patch(Style::default().fg(inactive_title_color()), mode);
    let tracked_style = selection.patch(
        if matches!(row.tracked_ref, TrackedRef::Unreadable) {
            GitValueStyle::Error.style()
        } else {
            Style::default().fg(inactive_title_color())
        },
        mode,
    );
    let sync_style = selection.patch(
        if matches!(row.status, Comparison::Unreadable) {
            GitValueStyle::Error.style()
        } else {
            Style::default().fg(inactive_title_color())
        },
        mode,
    );
    fit_table_line(
        Line::from(vec![
            Span::raw(" "),
            Span::styled(icon_cell, selection.patch(Style::default(), mode)),
            Span::styled(leading, data_style),
            Span::styled(
                left_column(&row.tracked_text(), layout.tracked),
                tracked_style,
            ),
            Span::styled(
                format!(
                    "{gap}{}",
                    right_column(
                        &fit_table_sync_text(&row.status_text(), layout.sync),
                        layout.sync,
                    ),
                    gap = " ".repeat(layout.column_gap())
                ),
                sync_style,
            ),
            Span::styled(
                fit_text(
                    &push_suffix,
                    layout.available.saturating_sub(
                        layout.lead + layout.branch + layout.tracked + layout.sync + 4,
                    ),
                )
                .into_owned(),
                data_style,
            ),
        ]),
        layout.available,
    )
}

// `render_worktree_header` and `worktree_row_line` render Worktrees with the shared
// `SyncColLayout`.

fn render_worktree_header(
    lines: &mut Vec<Line<'static>>,
    layout: &SyncColLayout,
    section_focus: SectionFocus,
) {
    let style = column_header_style(section_focus);
    if let SyncColumns::Reduced(columns) = layout.columns {
        lines.push(Line::styled(
            reduced_sync_text(
                layout,
                columns,
                SyncTableKind::Worktree,
                WORKTREES_NAME_HEADER,
                BRANCH_HEADER,
                SYNC_HEADER,
            ),
            style,
        ));
        return;
    }
    let leading = format!(
        " {}",
        left_column(
            WORKTREES_NAME_HEADER,
            layout.worktree_name.max(WORKTREES_NAME_HEADER.width())
        )
    );
    let pad = " ".repeat(layout.lead.saturating_sub(leading.width()));
    let trio = sync_trio(layout, BRANCH_HEADER, TRACKED_HEADER, SYNC_HEADER);
    lines.push(fit_table_line(
        Line::from(Span::styled(format!("{leading}{pad}{trio}"), style)),
        layout.available,
    ));
}

fn worktree_row_line(
    row: &WorktreeInfo,
    layout: &SyncColLayout,
    selection: PaneSelectionState,
    mode: ColorMode,
) -> Line<'static> {
    if let SyncColumns::Reduced(columns) = layout.columns {
        let style = selection.patch(Style::default().fg(inactive_title_color()), mode);
        let sync_style = selection.patch(
            if matches!(row.ahead_behind, Comparison::Unreadable) {
                GitValueStyle::Error.style()
            } else {
                Style::default().fg(inactive_title_color())
            },
            mode,
        );
        return reduced_sync_row(
            reduced_sync_text(
                layout,
                columns,
                SyncTableKind::Worktree,
                &row.name,
                worktree_branch_text(row),
                &panes::format_ahead_behind(row.ahead_behind),
            ),
            layout,
            style,
            sync_style,
        );
    }
    let sync_text = panes::format_ahead_behind(row.ahead_behind);
    let sync = right_column(&fit_table_sync_text(&sync_text, layout.sync), layout.sync);
    let leading = format!(" {}", left_column(&row.name, layout.worktree_name));
    let pad = " ".repeat(layout.lead.saturating_sub(leading.width()));
    let prefix = format!(
        "{leading}{pad}{}{gap}{}{gap}",
        left_column(worktree_branch_text(row), layout.branch),
        left_column(worktree_tracked_text(row), layout.tracked),
        gap = " ".repeat(layout.column_gap()),
    );
    let style = selection.patch(Style::default().fg(inactive_title_color()), mode);
    let sync_style = selection.patch(
        if matches!(row.ahead_behind, Comparison::Unreadable) {
            GitValueStyle::Error.style()
        } else {
            Style::default().fg(inactive_title_color())
        },
        mode,
    );
    fit_table_line(
        Line::from(vec![
            Span::styled(prefix, style),
            Span::styled(sync, sync_style),
        ]),
        layout.available,
    )
}

fn git_panel_title(data: &GitData) -> String {
    match &data.checkout {
        GitCheckout::Branch { name, .. } if !name.is_empty() => format!(" Git - {name} "),
        GitCheckout::Detached { short_sha } => format!(" Git - detached @ {short_sha} "),
        GitCheckout::Branch { .. }
        | GitCheckout::Unborn
        | GitCheckout::UnreadableHead
        | GitCheckout::Broken
        | GitCheckout::AwaitingProbe
        | GitCheckout::NotRepository => tui_pane::pane_title("Git", &PaneTitleCount::None),
    }
}

/// The state text an empty Git pane draws, so the body never stays blank.
const fn git_empty_text(checkout: &GitCheckout) -> Option<&'static str> {
    match checkout {
        GitCheckout::AwaitingProbe => Some(GIT_LOADING_TEXT),
        GitCheckout::NotRepository => Some(GIT_NOT_REPOSITORY_TEXT),
        GitCheckout::Broken
        | GitCheckout::UnreadableHead
        | GitCheckout::Unborn
        | GitCheckout::Detached { .. }
        | GitCheckout::Branch { .. } => None,
    }
}

/// Wrap the empty pane state with one cell on each side.
fn render_git_empty_text(frame: &mut Frame, area: Rect, checkout: &GitCheckout) {
    let Some(text) = git_empty_text(checkout) else {
        return;
    };
    let inner = tui_pane::frame_inner(area);
    let row = Rect {
        x: inner.x.saturating_add(GIT_EMPTY_TEXT_MARGIN),
        width: inner.width.saturating_sub(GIT_EMPTY_TEXT_MARGIN * 2),
        ..inner
    };
    let rows = message_rows(text, inner.width);
    let rows =
        render::clip_rows_with_ellipsis(&rows, usize::from(row.height), usize::from(row.width));
    let lines: Vec<Line<'static>> = rows.into_iter().map(Line::from).collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().fg(label_color())),
        row,
    );
}

/// Body of `GitPane::render`. Same pattern as
/// `cpu::render_cpu_pane_body`: typed parameters via `ctx`.
pub(super) fn render_git_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut GitPane,
    styles: &RenderStyles,
    ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = ctx.color_mode;
    let Some(git_data) = pane.content().cloned() else {
        pane.viewport.clear_surface();
        pane.clear_row_layout();
        return empty_git_chrome(tui_pane::pane_title("Git", &PaneTitleCount::None));
    };

    let flat_fields = panes::git_fields_from_data(&git_data);
    let description = panes::git_has_description_row(&git_data);
    let description_rows = description.row_count();
    let total_rows = description_rows
        + flat_fields.len()
        + git_data.pull_requests.rows.len()
        + git_data.remotes.listed().len()
        + git_data.worktrees.len();
    if total_rows == 0 && git_data.description.as_deref().is_none_or(str::is_empty) {
        pane.viewport.clear_surface();
        pane.clear_row_layout();
        render_git_empty_text(frame, area, &git_data.checkout);
        return empty_git_chrome(tui_pane::pane_title("Git", &PaneTitleCount::None));
    }

    pane.viewport.set_len(total_rows);
    // `pane.viewport.set_content_height(git_content_height(...))` includes headers and spacing from
    // `git_lower_content_height` plus the synced multiline description: these exceed the
    // addressable `total_rows`, so the pager must use rendered height.
    pane.viewport.set_content_height(git_content_height(
        usize::from(ctx.synced_description_height.rows()),
        description,
        git_lower_content_height(&git_data, &flat_fields, area.width.saturating_sub(2)),
    ));
    let pane_focus_state = pane.focus.pane_focus_state;
    let mut chrome = PaneFrameChrome {
        title: git_panel_title(&git_data),
        focused: matches!(pane_focus_state, PaneFocusState::Active),
        ..PaneFrameChrome::default()
    };
    let inner_area = tui_pane::frame_inner(area);

    let about_layout = render_git_about_section(
        frame,
        &GitAboutCtx {
            flat_fields: &flat_fields,
            data: &git_data,
            outer_area: area,
            inner_area,
            synced_description_height: ctx.synced_description_height,
            pane: &pane.viewport,
            focus: pane_focus_state,
        },
        mode,
    );

    if let GitAboutLayout::DescriptionWithSeparator { separator, .. } = about_layout {
        chrome.rules.push(separator);
    }
    let content_area = about_layout.content_area();

    {
        let viewport = &mut pane.viewport;
        viewport.set_content_area(content_area);
        viewport.set_viewport_rows(usize::from(content_area.height));
    }
    let git_ctx = GitRenderCtx {
        data: &git_data,
        fields: &flat_fields,
        pane: &pane.viewport,
        focus: pane_focus_state,
        styles,
        row_offset: description_rows,
        animation_elapsed: ctx.animation_elapsed,
    };
    let layout = render_git_column_inner(frame, &git_ctx, area, content_area, &mut chrome);
    pane.viewport.set_scroll_offset(layout.scroll_offset);
    pane.viewport.set_content_height(layout.content_height);
    pane.set_row_layout(
        match about_layout {
            GitAboutLayout::NoVisibleDescription { .. } => None,
            GitAboutLayout::DescriptionWithoutSeparator {
                description_rect, ..
            }
            | GitAboutLayout::DescriptionWithSeparator {
                description_rect, ..
            } => Some(description_rect),
        },
        content_area,
        description_rows,
        layout.row_spans,
    );
    chrome.labels.extend(tui_pane::overflow_affordance_label(
        area,
        tui_pane::ViewportOverflow::for_paged_content(
            pane.viewport.content_height(),
            pane.viewport.scroll_offset(),
            pane.viewport.visible_rows(),
        ),
        Style::default().fg(label_color()),
    ));
    let _ = ctx;
    chrome
}

/// The chrome an empty Git pane reports: the border always takes the
/// inactive shade, matching the dim block this path used to draw itself.
fn empty_git_chrome(title: impl Into<String>) -> PaneFrameChrome {
    PaneFrameChrome {
        title: title.into(),
        focused: false,
        ..PaneFrameChrome::default()
    }
}

/// Inputs for [`render_git_about_section`]. Grouped into a struct
/// so the function stays under the argument-count threshold.
struct GitAboutCtx<'a> {
    flat_fields:               &'a [DetailField],
    data:                      &'a GitData,
    outer_area:                Rect,
    inner_area:                Rect,
    synced_description_height: SyncedDescriptionHeight,
    pane:                      &'a Viewport,
    focus:                     PaneFocusState,
}

#[derive(Clone, Copy)]
enum GitAboutLayout {
    NoVisibleDescription {
        content_area: Rect,
    },
    DescriptionWithoutSeparator {
        content_area:     Rect,
        description_rect: Rect,
    },
    DescriptionWithSeparator {
        content_area:     Rect,
        description_rect: Rect,
        separator:        Rect,
    },
}

impl GitAboutLayout {
    const fn content_area(self) -> Rect {
        match self {
            Self::NoVisibleDescription { content_area }
            | Self::DescriptionWithoutSeparator { content_area, .. }
            | Self::DescriptionWithSeparator { content_area, .. } => content_area,
        }
    }
}

/// Render the About section (repo description) at the top of the Git panel,
/// separated from the rest of the pane by a horizontal rule the grid pass
/// draws. Returns the area below the separator for the scrolling content.
fn render_git_about_section(
    frame: &mut Frame,
    ctx: &GitAboutCtx<'_>,
    mode: ColorMode,
) -> GitAboutLayout {
    let inner_area = ctx.inner_area;

    let lower_content_height =
        git_lower_content_height(ctx.data, ctx.flat_fields, inner_area.width);
    let reserved_lower_height = u16::try_from(lower_content_height)
        .unwrap_or(u16::MAX)
        .min(super::constants::ABOUT_LOWER_RESERVED_ROWS)
        .min(inner_area.height.saturating_sub(2));
    let reserved_separator_height =
        u16::from(inner_area.height > reserved_lower_height.saturating_add(1));
    let baseline_max = inner_area
        .height
        .saturating_sub(reserved_lower_height.saturating_add(reserved_separator_height));

    // `DescriptionBlock::for_pane` rebuilds the wrapped rows used for the frame's synced
    // description height; `block.render_with_selection` renders those owned rows so the content
    // cannot drift from the height used for inter-pane synchronization.
    let block = DescriptionBlock::for_pane(
        &ctx.data.description,
        ctx.outer_area,
        EmptyDescriptionBehavior::RenderNothing,
    );
    let description_height = block.render_with_selection(
        frame,
        inner_area,
        ctx.synced_description_height,
        baseline_max,
        tui_pane::selection_state(ctx.pane, 0, ctx.focus),
        mode,
    );
    if description_height == 0 {
        return GitAboutLayout::NoVisibleDescription {
            content_area: inner_area,
        };
    }

    let description_rect = Rect {
        x:      inner_area.x,
        y:      inner_area.y,
        width:  inner_area.width,
        height: description_height,
    };
    let separator_y = inner_area.y.saturating_add(description_height);
    let has_room_for_separator = separator_y < inner_area.bottom();
    if !has_room_for_separator {
        return GitAboutLayout::DescriptionWithoutSeparator {
            content_area: Rect {
                x:      inner_area.x,
                y:      separator_y,
                width:  inner_area.width,
                height: 0,
            },
            description_rect,
        };
    }

    let separator = Rect {
        x:      ctx.outer_area.x,
        y:      separator_y,
        width:  ctx.outer_area.width,
        height: 1,
    };

    let content_y = separator_y.saturating_add(1);
    GitAboutLayout::DescriptionWithSeparator {
        content_area: Rect {
            x:      inner_area.x,
            y:      content_y,
            width:  inner_area.width,
            height: inner_area.bottom().saturating_sub(content_y),
        },
        description_rect,
        separator,
    }
}

/// Rows the Git pane's lower (scrolling) content occupies, below the About
/// section: the flat field rows plus the pull-request, remotes, and worktrees
/// blocks. Each of the remotes / worktrees blocks adds three header/spacing
/// rows when non-empty. Shared by the render path and the cross-project
/// top-row height measurement so the predicted height matches what renders.
pub(in crate::tui::panes) fn git_lower_content_height(
    data: &GitData,
    fields: &[DetailField],
    inner_width: u16,
) -> usize {
    let remotes_block = if data.remotes.listed().is_empty() {
        0
    } else {
        3 + data.remotes.listed().len()
    };
    let worktrees_block = if data.worktrees.is_empty() {
        0
    } else {
        3 + data.worktrees.len()
    };
    let pr_block = pull_request_block_height(&data.pull_requests, inner_width);
    let status_rows = if fields.contains(&DetailField::GithubStatus) {
        message_rows(&DetailField::GithubStatus.git_value(data), inner_width)
            .len()
            .saturating_sub(1)
    } else {
        0
    };
    let area = Rect::new(0, 0, inner_width, u16::MAX);
    let label_width = git_label_width(fields);
    let rate_rows = [DetailField::RateLimitCore, DetailField::RateLimitGraphQl]
        .into_iter()
        .filter(|field| fields.contains(field))
        .filter(|_| usize::from(inner_width) > *SPLIT_ROW_MIN_INNER_WIDTH)
        .filter(|field| {
            let label_width = git_field_label_width(data, *field, area, label_width);
            matches!(
                fit_rate_limit_value(
                    data,
                    *field,
                    build_field_value(data, *field),
                    git_field_value_width(*field, area, label_width),
                    usize::from(inner_width).saturating_sub(2),
                ),
                RateLimitValue::Stacked(_)
            )
        })
        .count();
    fields.len() + rate_rows + status_rows + pr_block + remotes_block + worktrees_block
}

/// `GitDescription::Present` includes the About section in `git_content_height`;
/// `GitDescription::Absent` omits its description and separator rows.
#[derive(Clone, Copy)]
pub(in crate::tui) enum GitDescription {
    Present,
    Absent,
}

impl GitDescription {
    pub(in crate::tui::panes) const fn row_count(self) -> usize {
        match self {
            Self::Present => 1,
            Self::Absent => 0,
        }
    }
}

/// Total vertical rows the Git pane's content occupies. When the repo has a
/// description the About section renders, contributing the synced description
/// height plus the separator above the lower content; otherwise the section is
/// absent and only the lower content occupies the pane. Shared by the render
/// path (the viewport's scroll-overflow extent) and the cross-project top-row
/// measurement so the pager and the row height agree on what renders.
pub(in crate::tui::panes) const fn git_content_height(
    synced_description_height: usize,
    description: GitDescription,
    lower_content_height: usize,
) -> usize {
    match description {
        GitDescription::Present => synced_description_height + 1 + lower_content_height,
        GitDescription::Absent => lower_content_height,
    }
}

fn pull_request_block_height(section: &PullRequestSection, inner_width: u16) -> usize {
    if section.rows.is_empty()
        && matches!(section.state, PullRequestSectionState::HiddenConfirmedEmpty)
    {
        return 0;
    }
    let row_height = if section.rows.is_empty() {
        message_rows(&pull_request_status_text(section), inner_width).len()
    } else {
        1 + section.rows.len()
    };
    let truncated = usize::from(matches!(
        section.completeness,
        Some(PullRequestCompleteness::Truncated { .. })
    ));
    2 + row_height + truncated
}

#[cfg(test)]
mod tests {
    use tui_pane::ColorMode;

    use super::*;
    use crate::project::AheadBehind;
    use crate::project::Comparison;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn section_title_with_count_keeps_the_suffix_when_shortened() {
        let word = "Pull Requests";
        for (title, compact) in [
            ("Pull Requests (1000)", "Pull Requests (1000)"),
            ("Pull Requests (1 of 1000)", "Pull Requests (1000)"),
            ("Pull Requests (1000) +", "Pull Requests (1000) +"),
            ("Pull Requests (1 of 1000) +", "Pull Requests (1000) +"),
        ] {
            assert_eq!(section_title_with_count(title, title.width()), title);
            assert_eq!(section_title_with_count(title, 23), compact);
            assert_eq!(section_title_with_count(title, word.width()), word);
        }
    }

    #[test]
    fn section_for_pos_maps_flat_indices() {
        assert_eq!(
            section_for_pos(0, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::Flat(0))
        );
        assert_eq!(
            section_for_pos(2, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::Flat(2))
        );
    }

    #[test]
    fn section_for_pos_maps_pull_request_indices() {
        assert_eq!(
            section_for_pos(3, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::PullRequest(0))
        );
    }

    #[test]
    fn section_for_pos_maps_remote_indices() {
        assert_eq!(
            section_for_pos(4, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::Remote(0))
        );
        assert_eq!(
            section_for_pos(5, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::Remote(1))
        );
    }

    #[test]
    fn section_for_pos_maps_worktree_indices() {
        assert_eq!(
            section_for_pos(6, 3, 1, 2, 1),
            GitSectionPosition::InSection(Section::Worktree(0))
        );
    }

    #[test]
    fn section_for_pos_reports_outside_sections() {
        assert_eq!(
            section_for_pos(7, 3, 1, 2, 1),
            GitSectionPosition::OutsideSections
        );
        assert_eq!(
            section_for_pos(0, 0, 0, 0, 0),
            GitSectionPosition::OutsideSections
        );
    }

    #[test]
    fn remotes_header_labels_sync_column() {
        let layout = sync_col_layout(&[], &[], WIDE_PANE);
        let mut lines = Vec::new();

        render_remote_header(&mut lines, &layout, SectionFocus::Focused);

        let text = line_text(&lines[0]);
        assert!(text.contains("Branch"));
        assert!(text.contains("Tracked"));
        // `render_remote_header` places the right-aligned Sync column at the end of `text`.
        assert!(text.ends_with("Sync"));
    }

    #[test]
    fn pull_request_header_labels_title_column() {
        let row = PullRequestRow {
            number:      1,
            title:       "feat: show open pull requests".to_string(),
            url:         String::new(),
            state_label: "ready",
            polling:     PullRequestPolling::Idle,
            branch:      "natepiano:feat/open-prs".to_string(),
            base:        "main".to_string(),
        };
        let widths = pull_request_col_widths(&[row], 80, Duration::ZERO);
        let mut lines = Vec::new();

        render_pull_request_header(&mut lines, &widths, SectionFocus::Focused);

        assert!(line_text(&lines[0]).contains("Status"));
        assert!(line_text(&lines[0]).contains("Branch"));
        assert!(line_text(&lines[0]).contains("Title"));
    }

    #[test]
    fn pull_request_row_is_single_truncated_line() {
        let mode = ColorMode::Colored;
        let row = PullRequestRow {
            number:      1,
            title:       "feat: show open pull requests".to_string(),
            url:         String::new(),
            state_label: "ready",
            polling:     PullRequestPolling::Idle,
            branch:      "natepiano:feat/open-prs".to_string(),
            base:        "main".to_string(),
        };
        let widths = pull_request_col_widths(std::slice::from_ref(&row), 46, Duration::ZERO);

        let line = pull_request_row_line(
            &row,
            &widths,
            PaneSelectionState::Unselected,
            Duration::ZERO,
            mode,
        );
        let text = line_text(&line);

        assert!(text.starts_with(" #1  ready"));
        assert!(text.contains(FIT_TEXT_ELLIPSIS));
    }

    #[test]
    fn pull_request_row_marks_polling_checks() {
        let mode = ColorMode::Colored;
        let row = PullRequestRow {
            number:      1,
            title:       "feat: show open pull requests".to_string(),
            url:         String::new(),
            state_label: "checks",
            polling:     PullRequestPolling::Active,
            branch:      "natepiano:feat/open-prs".to_string(),
            base:        "main".to_string(),
        };
        let widths = pull_request_col_widths(std::slice::from_ref(&row), 80, Duration::ZERO);

        let line = pull_request_row_line(
            &row,
            &widths,
            PaneSelectionState::Unselected,
            Duration::ZERO,
            mode,
        );

        assert!(line_text(&line).contains(ACTIVITY_SPINNER.frame_at(Duration::ZERO)));
        assert!(line.spans.iter().any(|span| {
            span.content.as_ref() == ACTIVITY_SPINNER.frame_at(Duration::ZERO)
                && span.style.fg == Some(accent_color())
        }));
    }

    /// A pane width wider than any test layout, so the flexible columns
    /// never truncate.
    const WIDE_PANE: usize = 200;

    fn sample_remote() -> RemoteRow {
        RemoteRow {
            name:            "origin".to_string(),
            icon:            GIT_LOCAL,
            display_url:     "natepiano/bevy_window_manager".to_string(),
            branch:          "main".to_string(),
            tracked_ref:     TrackedRef::Named("origin/main".to_string()),
            status:          Comparison::Counted(AheadBehind {
                ahead:  0,
                behind: 0,
            }),
            full_url:        None,
            push_annotation: None,
        }
    }

    fn sample_worktree() -> WorktreeInfo {
        WorktreeInfo {
            name:         "bevy_window_manager_bevy_update".to_string(),
            path:         String::new(),
            branch:       Some("update/bevy_0.19.0".to_string()),
            tracked:      Some("main".to_string()),
            ahead_behind: Comparison::Counted(AheadBehind {
                ahead:  0,
                behind: 0,
            }),
        }
    }

    #[test]
    fn wide_remotes_keep_the_icon_url_and_column_spacing() {
        let remote = sample_remote();
        let worktree = sample_worktree();
        let layout = sync_col_layout(
            std::slice::from_ref(&remote),
            std::slice::from_ref(&worktree),
            WIDE_PANE,
        );
        let line = remote_row_line(
            &remote,
            &layout,
            PaneSelectionState::Unselected,
            ColorMode::Colored,
        );

        assert_eq!(
            line_text(&line),
            " 📁 origin  natepiano/bevy_window_manager  main                origin/main    ☑️"
        );
    }

    #[test]
    fn remotes_keep_the_icon_and_url_only_after_the_trailing_columns_fit() {
        let remote = sample_remote();
        let worktree = sample_worktree();
        for width in [15, 22, 49, 50, 80, 95] {
            let layout = sync_col_layout(
                std::slice::from_ref(&remote),
                std::slice::from_ref(&worktree),
                width,
            );
            let text = line_text(&remote_row_line(
                &remote,
                &layout,
                PaneSelectionState::Unselected,
                ColorMode::Colored,
            ));
            if width < 50 {
                assert!(!text.contains("📁"), "{width}: {text}");
                assert!(
                    !text.split_whitespace().any(|token| token == "n…"),
                    "{width}: {text}"
                );
                assert_eq!(
                    text.split_whitespace().count(),
                    match width {
                        15 => 2,
                        22 => 3,
                        _ => 4,
                    },
                    "{width}: {text}"
                );
            } else {
                assert!(text.starts_with(" 📁 "), "{width}: {text}");
                let tokens = text.split_whitespace().collect::<Vec<_>>();
                let url = tokens[2];
                assert!(url.width() >= 2, "{width}: {text}");
                let suffix = url.strip_prefix('…').unwrap_or(url);
                assert!(remote.display_url.ends_with(suffix), "{width}: {text}");
                assert!(
                    text.contains("main                origin/main"),
                    "{width}: {text}"
                );
                assert!(text.width() <= width, "{width}: {text}");
            }
        }
    }

    #[test]
    fn remotes_sync_values_align_right() {
        let mode = ColorMode::Colored;
        let row = sample_remote();
        let layout = sync_col_layout(std::slice::from_ref(&row), &[], WIDE_PANE);

        let line = remote_row_line(&row, &layout, PaneSelectionState::Unselected, mode);

        // `remote_row_line` right-aligns the Sync column at the end of `line`, so no trailing
        // padding follows.
        assert!(line_text(&line).ends_with("☑️"));
    }

    #[test]
    fn worktree_sync_values_align_right() {
        let mode = ColorMode::Colored;
        let row = sample_worktree();
        let layout = sync_col_layout(&[], std::slice::from_ref(&row), WIDE_PANE);

        let line = worktree_row_line(&row, &layout, PaneSelectionState::Unselected, mode);

        assert!(line_text(&line).ends_with("☑️"));
    }

    #[test]
    fn remotes_and_worktrees_columns_line_up() {
        let remote = sample_remote();
        let wt = sample_worktree();
        let layout = sync_col_layout(
            std::slice::from_ref(&remote),
            std::slice::from_ref(&wt),
            WIDE_PANE,
        );

        let mut remote_header = Vec::new();
        render_remote_header(&mut remote_header, &layout, SectionFocus::Focused);
        let mut worktree_header = Vec::new();
        render_worktree_header(&mut worktree_header, &layout, SectionFocus::Focused);

        let remote_text = line_text(&remote_header[0]);
        let worktree_text = line_text(&worktree_header[0]);
        // `remote_text` and `worktree_text` place Branch, Tracked and Sync at matching columns;
        // their leading ASCII text makes byte indices equal display columns.
        assert_eq!(remote_text.find("Branch"), worktree_text.find("Branch"));
        assert_eq!(remote_text.find("Tracked"), worktree_text.find("Tracked"));
        assert!(remote_text.ends_with("Sync"));
        assert!(worktree_text.ends_with("Sync"));
    }

    #[test]
    fn flex_columns_truncate_before_trio() {
        let mode = ColorMode::Colored;
        let remote = sample_remote();
        let wt = sample_worktree();
        // `sync_col_layout(..., 67)` shrinks the URL and Name columns while preserving full Branch,
        // Tracked and Sync widths.
        let layout = sync_col_layout(std::slice::from_ref(&remote), std::slice::from_ref(&wt), 67);

        let remote_line = line_text(&remote_row_line(
            &remote,
            &layout,
            PaneSelectionState::Unselected,
            mode,
        ));
        let worktree_line = line_text(&worktree_row_line(
            &wt,
            &layout,
            PaneSelectionState::Unselected,
            mode,
        ));

        // `remote_line` and `worktree_line` ellipsis-truncate their flexible columns...
        assert!(remote_line.contains(FIT_TEXT_ELLIPSIS));
        assert!(worktree_line.contains(FIT_TEXT_ELLIPSIS));
        // ...while preserving the Sync delta at the right edge of both rows.
        assert!(remote_line.ends_with("☑️"));
        assert!(worktree_line.ends_with("☑️"));
    }

    #[test]
    fn flex_columns_stop_shrinking_at_floor() {
        let remote = sample_remote();
        // `sync_col_layout(..., 4)` keeps `layout.remote_url` at `MIN_FLEX_COL`; the line clips
        // instead of shrinking the URL column to nothing.
        let layout = sync_col_layout(std::slice::from_ref(&remote), &[], 4);

        assert_eq!(layout.remote_url, MIN_FLEX_COL);
    }
}

#[cfg(test)]
mod moved_facade_tests {
    use tui_pane::error_color;

    use super::field_value_style;
    use super::git_label_width;
    use crate::tui::panes::GitCheckout;
    use crate::tui::panes::GitData;
    use crate::tui::panes::HeadRelation;
    use crate::tui::panes::pane_data::DetailField;

    #[test]
    fn git_label_width_uses_ahead_behind_label() {
        let fields = vec![DetailField::VsLocal];

        assert_eq!(git_label_width(&fields), "Ahead/Behind".len());
    }
    #[test]
    fn unreadable_branch_relation_uses_error_color() {
        let data = GitData {
            checkout: GitCheckout::Branch {
                name:     "main".into(),
                relation: HeadRelation::Unreadable,
            },
            ..GitData::default()
        };
        assert_eq!(
            field_value_style(&data, DetailField::Head).fg,
            Some(error_color())
        );
    }
}
