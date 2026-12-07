use ratatui::Frame;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::text::Text;
use ratatui::widgets::Paragraph;
use tui_pane::ColorMode;
#[cfg(target_os = "macos")]
use tui_pane::CoreCluster;
use tui_pane::CpuUsage;
use tui_pane::Hittable;
use tui_pane::PaneFocusState;
use tui_pane::PaneFrameChrome;
use tui_pane::RenderFocus;
use tui_pane::Renderable;
use tui_pane::Viewport;
use tui_pane::ViewportOverflow;
use tui_pane::accent_color;
use tui_pane::error_color;
use tui_pane::label_color;
use tui_pane::text_default;
use tui_pane::warning_color;

use super::monitor_slot::CpuMonitorSlot;
use super::monitor_slot::CpuSamplePhase;
use super::panel_layout::CpuPanelLayout;
use super::panel_layout::GpuRows;
use crate::channel::Receiver;
use crate::config::CpuConfig;
use crate::tui::hit_test::HoverTarget;
use crate::tui::panes::PaneId;
use crate::tui::panes::constants::CPU_BAR_WIDTH;
use crate::tui::panes::constants::CPU_BREAKDOWN_ROWS;
use crate::tui::panes::constants::CPU_PINNED_HEAD_ROWS;
use crate::tui::render_context::PaneRenderCtx;
use crate::tui::startup_services::StartupServices;
use crate::tui::theme_roles;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuSelectableRow {
    CoreCount,
    Total,
    Core(usize),
    System,
    User,
    Idle,
    #[cfg(target_os = "macos")]
    GpuCores,
    #[cfg(target_os = "macos")]
    GpuDevice,
    #[cfg(target_os = "macos")]
    GpuRenderer,
    #[cfg(target_os = "macos")]
    GpuTiler,
    Gpu,
}

impl CpuSelectableRow {
    const fn logical_index(self, core_count: usize) -> usize {
        match self {
            Self::CoreCount => 0,
            Self::Total => 1,
            Self::Core(index) => index + 2,
            Self::System => core_count + 2,
            Self::User => core_count + 3,
            Self::Idle => core_count + 4,
            #[cfg(target_os = "macos")]
            Self::GpuCores => core_count + 5,
            #[cfg(target_os = "macos")]
            Self::GpuDevice => core_count + 6,
            #[cfg(target_os = "macos")]
            Self::GpuRenderer => core_count + 7,
            #[cfg(target_os = "macos")]
            Self::GpuTiler => core_count + 8,
            Self::Gpu => core_count + 5,
        }
    }
}

/// Availability of one metric reported by the GPU monitor.
enum GpuMetric<T> {
    Available(T),
    Missing,
}

impl<T> From<Option<T>> for GpuMetric<T> {
    fn from(value: Option<T>) -> Self { value.map_or_else(|| Self::Missing, Self::Available) }
}

#[derive(Clone, Copy)]
struct BreakdownRowSpec<'a> {
    area:        Rect,
    logical_row: usize,
    label:       &'a str,
    percent:     u8,
    color:       Color,
}

struct CpuRowSelection<'a> {
    viewport:   &'a Viewport,
    focus:      PaneFocusState,
    color_mode: ColorMode,
}

impl CpuRowSelection<'_> {
    fn paint(&self, frame: &mut Frame, area: Rect, logical_row: usize) {
        theme_roles::paint_selection(
            frame,
            area,
            tui_pane::selection_state(self.viewport, logical_row, self.focus),
            self.color_mode,
        );
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
enum CoreClusterLabel {
    Unmapped,
    Mapped(CoreCluster),
}

#[cfg(target_os = "macos")]
impl From<Option<CoreCluster>> for CoreClusterLabel {
    fn from(cluster: Option<CoreCluster>) -> Self { cluster.map_or(Self::Unmapped, Self::Mapped) }
}

// `CpuPane` owns CPU samples, focus, viewport and per-row hit-test rectangles.
pub struct CpuPane {
    pub viewport:     Viewport,
    pub focus:        RenderFocus,
    sample_phase:     CpuSamplePhase,
    monitor:          CpuMonitorSlot,
    startup_services: StartupServices,
    /// Per-rendered-row `(Rect, logical_row)` recorded each frame
    /// so `Hittable::hit_test_at` can map `pos` back to the logical
    /// row. CPU rows are non-uniform (aggregate, per-core,
    /// breakdown, GPU) so a flat `viewport.pos_to_local_row` won't
    /// work.
    row_rects:        Vec<(Rect, usize)>,
}

impl CpuPane {
    #[cfg(test)]
    pub(in crate::tui) fn install_sample_for_test(&mut self, usage: CpuUsage) {
        self.sample_phase = CpuSamplePhase::Sampled(usage);
    }

    pub fn new(cpu_config: &CpuConfig, startup_services: StartupServices) -> Self {
        let monitor = CpuMonitorSlot::new(cpu_config, &startup_services);
        Self {
            viewport: Viewport::new(),
            focus: RenderFocus::inactive(),
            sample_phase: monitor.initial_sample_phase(),
            monitor,
            startup_services,
            row_rects: Vec::new(),
        }
    }

    /// Drain samples and report whether the pane's visible sample state changed.
    pub fn tick(&mut self) -> bool {
        let Some(cpu_usage) = self.monitor.latest() else {
            return false;
        };
        let next = CpuSamplePhase::Sampled(cpu_usage);
        if self.sample_phase == next {
            return false;
        }
        self.sample_phase = next;
        true
    }

    /// The monitor's sample-channel receiver, for registering in the
    /// render-loop `Select` so a new CPU sample wakes the loop. Register
    /// only — `tick` remains the sole drain. Gate registration on
    /// [`is_sampling`](Self::is_sampling).
    pub const fn sample_rx(&self) -> &Receiver<CpuUsage> { self.monitor.receiver() }

    /// Whether the monitor's worker spawned and is producing samples.
    /// `false` means [`sample_rx`](Self::sample_rx) is disconnected and
    /// must not be registered in a `Select` (it would report permanently
    /// ready and busy-spin the loop).
    pub const fn is_sampling(&self) -> bool { self.monitor.is_sampling() }

    pub fn reset(&mut self, cpu_config: &CpuConfig) {
        self.monitor = CpuMonitorSlot::new(cpu_config, &self.startup_services);
        self.sample_phase = self.monitor.initial_sample_phase();
        self.viewport.clear_surface();
        self.clear_row_rects();
    }

    const fn sample_phase(&self) -> &CpuSamplePhase { &self.sample_phase }

    pub const fn core_count(&self) -> usize { self.sample_phase.core_count() }

    pub fn set_row_rects(&mut self, rects: Vec<(Rect, usize)>) { self.row_rects = rects; }

    pub fn clear_row_rects(&mut self) { self.row_rects.clear(); }
}

impl Renderable<PaneRenderCtx<'_>> for CpuPane {
    fn render(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        ctx: &PaneRenderCtx<'_>,
    ) -> Option<PaneFrameChrome> {
        Some(render_cpu_pane_body(frame, area, self, ctx))
    }
}

impl Hittable<HoverTarget> for CpuPane {
    fn hit_test_at(&self, pos: Position) -> Option<HoverTarget> {
        let (_rect, row) = self
            .row_rects
            .iter()
            .find(|(rect, _)| rect.contains(pos))
            .copied()?;
        Some(HoverTarget::PaneRow {
            pane: PaneId::Cpu,
            row,
        })
    }
}

/// One scrolling core row: the usage bar with the 1-based core number
/// embedded in the bar's leftmost cells, right-aligned to `number_width` and
/// followed by a one-cell margin before the block glyphs. Digits render in
/// the default text color; the fill behind the number and margin is drawn as
/// background shading, so the bar still spans its full width.
///
/// On macOS a `P` / `E` cluster marker follows the core number. The cluster
/// map is all-or-nothing, so either every row carries a marker or none do and
/// the number field keeps one width across the pane.
fn cpu_bar_line(
    core_number: usize,
    number_width: usize,
    percent: u8,
    #[cfg(target_os = "macos")] core_cluster_label: CoreClusterLabel,
    cpu_cfg: &CpuConfig,
) -> Line<'static> {
    let filled = tui_pane::cpu_filled_cells(percent);
    let severity = tui_pane::cpu_severity(
        percent,
        cpu_cfg.low_utilization_max_percent,
        cpu_cfg.medium_utilization_max_percent,
    )
    .color();
    #[cfg(target_os = "macos")]
    let number_text = match core_cluster_label {
        CoreClusterLabel::Unmapped => format!("{core_number:>number_width$} "),
        CoreClusterLabel::Mapped(core_cluster) => {
            let marker = match core_cluster {
                CoreCluster::Performance => "P",
                CoreCluster::Efficiency => "E",
            };
            format!("{core_number:>number_width$} {marker} ")
        },
    };
    #[cfg(not(target_os = "macos"))]
    let number_text = format!("{core_number:>number_width$} ");
    // The embedded label consumes bar cells. Positive usage must still leave
    // at least one visible block after it, even when rounding falls in the label.
    let filled = match percent {
        0 => 0,
        _ => filled.max(number_text.len() + 1).min(CPU_BAR_WIDTH),
    };
    let (number_on_filled, number_past_fill) = number_text.split_at(filled.min(number_text.len()));
    let number_filled_span = Span::styled(
        number_on_filled.to_string(),
        Style::default()
            .fg(theme_roles::cpu_bar_label_color())
            .bg(severity),
    );
    let number_empty_span = Span::styled(
        number_past_fill.to_string(),
        Style::default().fg(text_default()),
    );
    let filled_span = Span::styled(
        "█".repeat(filled.saturating_sub(number_text.len())),
        Style::default().fg(severity).bg(severity),
    );
    let empty_span = Span::styled(
        " ".repeat(CPU_BAR_WIDTH.saturating_sub(filled.max(number_text.len()))),
        Style::default().fg(tui_pane::cpu_blank_bar_color()),
    );
    let percent_span = Span::raw(format!("{percent:>3}%"));
    Line::from(vec![
        Span::raw(" "),
        number_filled_span,
        number_empty_span,
        filled_span,
        empty_span,
        Span::raw(" "),
        percent_span,
        Span::raw(" "),
    ])
}

/// Single-line GPU percent row. Missing metrics keep their label and show
/// a dim en dash in the value column.
fn gpu_metric_line(
    label: &str,
    percent: Option<u8>,
    cpu_cfg: &CpuConfig,
    width: u16,
) -> Line<'static> {
    let value = match GpuMetric::from(percent) {
        GpuMetric::Missing => Span::styled("–", Style::default().add_modifier(Modifier::DIM)),
        GpuMetric::Available(percent) => {
            let severity = tui_pane::cpu_severity(
                percent,
                cpu_cfg.low_utilization_max_percent,
                cpu_cfg.medium_utilization_max_percent,
            )
            .color();
            Span::styled(format!("{percent:>3}%"), Style::default().fg(severity))
        },
    };
    value_span_line(label, value, width)
}

#[cfg(target_os = "macos")]
fn gpu_core_count_line(core_count: Option<u16>, width: u16) -> Line<'static> {
    let value = match GpuMetric::from(core_count) {
        GpuMetric::Missing => Span::styled("–", Style::default().add_modifier(Modifier::DIM)),
        GpuMetric::Available(core_count) => {
            Span::styled(core_count.to_string(), Style::default().fg(text_default()))
        },
    };
    value_span_line("GPU cores", value, width)
}

/// Pinned `CPU cores` head row: the live CPU core count.
fn cpu_core_count_line(core_count: usize, width: u16) -> Line<'static> {
    value_line("CPU cores", core_count.to_string(), text_default(), width)
}

/// Pinned `Total` head row: aggregate CPU utilization.
fn total_line(percent: u8, width: u16) -> Line<'static> {
    value_line("Total", format!("{percent:>3}%"), text_default(), width)
}

/// One `label  value` row: the label in label color on the left, the value
/// right-aligned in `value_color`, padded to `width`. No trailing colon.
fn value_line(label: &str, value_text: String, value_color: Color, width: u16) -> Line<'static> {
    value_span_line(
        label,
        Span::styled(value_text, Style::default().fg(value_color)),
        width,
    )
}

fn value_span_line(label: &str, value: Span<'static>, width: u16) -> Line<'static> {
    let space_count = usize::from(width)
        .saturating_sub(label.len().saturating_add(value.width()).saturating_add(2));
    Line::from(vec![
        Span::raw(" "),
        Span::styled(label.to_string(), Style::default().fg(label_color())),
        Span::raw(" ".repeat(space_count)),
        value,
        Span::raw(" "),
    ])
}

/// System / user / idle breakdown row: a label in label color with the
/// percent right-aligned in its fixed `color`.
fn metric_line(label: &str, percent: u8, color: Color, width: u16) -> Line<'static> {
    value_line(label, format!("{percent:>3}%"), color, width)
}

const fn cpu_panel_title() -> &'static str { " CPU / GPU " }

fn render_selectable_row(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    area: Rect,
    logical_row: usize,
    paragraph: Paragraph<'static>,
) {
    frame.render_widget(paragraph, area);
    selection.paint(frame, area, logical_row);
    row_rects.push((area, logical_row));
}

/// Report the band dividers, full pane width so the grid pass tees each
/// one into the side borders it runs into.
fn push_cpu_dividers(area: Rect, layout: &CpuPanelLayout, chrome: &mut PaneFrameChrome) {
    chrome.rules.extend([
        Rect {
            x:      area.x,
            y:      layout.cores_divider.y,
            width:  area.width,
            height: 1,
        },
        Rect {
            x:      area.x,
            y:      layout.gpu_divider.y,
            width:  area.width,
            height: 1,
        },
    ]);
}

fn render_head_rows(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    render_selectable_row(
        frame,
        selection,
        row_rects,
        layout.core_count_row,
        CpuSelectableRow::CoreCount.logical_index(layout.core_count),
        Paragraph::new(cpu_core_count_line(
            usage.cores.len(),
            layout.core_count_row.width,
        )),
    );
    render_selectable_row(
        frame,
        selection,
        row_rects,
        layout.total,
        CpuSelectableRow::Total.logical_index(layout.core_count),
        Paragraph::new(total_line(usage.total_percent, layout.total.width)),
    );
}

fn render_core_rows(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    cpu_config: &CpuConfig,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    let end = layout
        .band_offset
        .saturating_add(layout.band_visible())
        .min(usage.cores.len());
    let number_width = layout.core_count.to_string().len();
    for (slot, core_index) in (layout.band_offset..end).enumerate() {
        let cpu_core_usage = &usage.cores[core_index];
        let logical_row = CpuSelectableRow::Core(core_index).logical_index(layout.core_count);
        let area = Rect {
            x:      layout.cores.x,
            y:      layout
                .cores
                .y
                .saturating_add(u16::try_from(slot).unwrap_or(u16::MAX)),
            width:  layout.cores.width,
            height: 1,
        };
        render_selectable_row(
            frame,
            selection,
            row_rects,
            area,
            logical_row,
            Paragraph::new(cpu_bar_line(
                core_index + 1,
                number_width,
                cpu_core_usage.percent,
                #[cfg(target_os = "macos")]
                CoreClusterLabel::from(cpu_core_usage.cluster),
                cpu_config,
            )),
        );
    }
}

fn render_breakdown_row(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    breakdown_row_spec: BreakdownRowSpec<'_>,
) {
    render_selectable_row(
        frame,
        selection,
        row_rects,
        breakdown_row_spec.area,
        breakdown_row_spec.logical_row,
        Paragraph::new(metric_line(
            breakdown_row_spec.label,
            breakdown_row_spec.percent,
            breakdown_row_spec.color,
            breakdown_row_spec.area.width,
        )),
    );
}

fn render_gpu_rows(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    cpu_cfg: &CpuConfig,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    match layout.gpu_rows {
        GpuRows::Unavailable => render_selectable_row(
            frame,
            selection,
            row_rects,
            layout.gpu,
            CpuSelectableRow::Gpu.logical_index(layout.core_count),
            Paragraph::new(value_line(
                "GPU",
                "unavailable".to_string(),
                warning_color(),
                layout.gpu.width,
            )),
        ),
        GpuRows::Metrics => {
            render_gpu_metrics(frame, selection, row_rects, cpu_cfg, usage, layout);
        },
    }
}

#[cfg(target_os = "macos")]
fn render_gpu_metrics(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    cpu_cfg: &CpuConfig,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    let gpu = usage.gpu;
    let gpu_row = |offset: u16| Rect {
        y: layout.gpu.y.saturating_add(offset),
        height: 1,
        ..layout.gpu
    };
    let mut render = |row: CpuSelectableRow, area: Rect, line: Line<'static>| {
        render_selectable_row(
            frame,
            selection,
            row_rects,
            area,
            row.logical_index(layout.core_count),
            Paragraph::new(line),
        );
    };
    render(
        CpuSelectableRow::GpuCores,
        gpu_row(0),
        gpu_core_count_line(gpu.core_count, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuDevice,
        gpu_row(1),
        gpu_metric_line("Device", gpu.device_percent, cpu_cfg, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuRenderer,
        gpu_row(2),
        gpu_metric_line("Renderer", gpu.renderer_percent, cpu_cfg, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuTiler,
        gpu_row(3),
        gpu_metric_line("Tiler", gpu.tiler_percent, cpu_cfg, layout.gpu.width),
    );
}

/// Single aggregate `GPU` row on platforms that expose only device
/// utilization (Linux, Windows).
#[cfg(not(target_os = "macos"))]
fn render_gpu_metrics(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    cpu_cfg: &CpuConfig,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    render_selectable_row(
        frame,
        selection,
        row_rects,
        layout.gpu,
        CpuSelectableRow::Gpu.logical_index(layout.core_count),
        Paragraph::new(gpu_metric_line(
            "GPU",
            usage.gpu.device_percent,
            cpu_cfg,
            layout.gpu.width,
        )),
    );
}

const fn sync_cpu_pane_state(viewport: &mut Viewport, inner: Rect, layout: &CpuPanelLayout) {
    viewport.set_len(
        CPU_PINNED_HEAD_ROWS + layout.core_count + CPU_BREAKDOWN_ROWS + layout.gpu_rows.count(),
    );
    viewport.set_content_area(inner);
    viewport.set_scroll_offset(layout.band_offset);
}

fn render_cpu_metric_rows(
    frame: &mut Frame,
    selection: &CpuRowSelection<'_>,
    row_rects: &mut Vec<(Rect, usize)>,
    cpu_config: &CpuConfig,
    usage: &CpuUsage,
    layout: &CpuPanelLayout,
) {
    render_head_rows(frame, selection, row_rects, usage, layout);
    render_core_rows(frame, selection, row_rects, cpu_config, usage, layout);
    render_breakdown_row(
        frame,
        selection,
        row_rects,
        BreakdownRowSpec {
            area:        layout.system,
            logical_row: CpuSelectableRow::System.logical_index(layout.core_count),
            label:       "System",
            percent:     usage.breakdown.system,
            color:       error_color(),
        },
    );
    render_breakdown_row(
        frame,
        selection,
        row_rects,
        BreakdownRowSpec {
            area:        layout.user,
            logical_row: CpuSelectableRow::User.logical_index(layout.core_count),
            label:       "User",
            percent:     usage.breakdown.user,
            color:       accent_color(),
        },
    );
    render_breakdown_row(
        frame,
        selection,
        row_rects,
        BreakdownRowSpec {
            area:        layout.idle,
            logical_row: CpuSelectableRow::Idle.logical_index(layout.core_count),
            label:       "Idle",
            percent:     usage.breakdown.idle,
            color:       text_default(),
        },
    );
    render_gpu_rows(frame, selection, row_rects, cpu_config, usage, layout);
}

fn render_cpu_pane_body(
    frame: &mut Frame,
    area: Rect,
    pane: &mut CpuPane,
    pane_render_ctx: &PaneRenderCtx<'_>,
) -> PaneFrameChrome {
    let mode = pane_render_ctx.color_mode;
    let inner = tui_pane::frame_inner(area);
    let mut chrome = PaneFrameChrome {
        title: cpu_panel_title().to_string(),
        focused: pane.focus.is_focused(),
        ..PaneFrameChrome::default()
    };

    if inner.height == 0 {
        pane.viewport.clear_surface();
        pane.clear_row_rects();
        return chrome;
    }

    render_cpu_sample_phase(
        frame,
        inner,
        area,
        pane,
        &pane_render_ctx.config.current().cpu,
        &mut chrome,
        mode,
    );
    chrome
}

fn render_cpu_sample_phase(
    frame: &mut Frame,
    inner: Rect,
    area: Rect,
    pane: &mut CpuPane,
    cpu_cfg: &CpuConfig,
    chrome: &mut PaneFrameChrome,
    mode: ColorMode,
) {
    let usage = match pane.sample_phase() {
        CpuSamplePhase::AwaitingFirstSample { core_count } => {
            let lines = vec![
                cpu_core_count_line(*core_count, inner.width),
                Line::from(" Sampling…"),
            ];
            render_cpu_status(frame, inner, pane, lines);
            return;
        },
        CpuSamplePhase::Suppressed => {
            render_cpu_status(frame, inner, pane, " Monitoring off");
            return;
        },
        CpuSamplePhase::Unavailable => {
            render_cpu_status(frame, inner, pane, " Unavailable");
            return;
        },
        CpuSamplePhase::Sampled(usage) => usage,
    };
    let core_count = usage.cores.len();
    let cursor_pos = pane.viewport.pos();
    let layout = CpuPanelLayout::new(
        inner,
        core_count,
        GpuRows::from(usage.gpu),
        cursor_pos,
        pane.viewport.scroll_offset(),
    );

    push_cpu_dividers(area, &layout, chrome);

    let mut row_rects: Vec<(Rect, usize)> = Vec::new();
    let selection = CpuRowSelection {
        viewport:   &pane.viewport,
        focus:      pane.focus.pane_focus_state,
        color_mode: mode,
    };
    render_cpu_metric_rows(frame, &selection, &mut row_rects, cpu_cfg, usage, &layout);
    if let Some(label) = tui_pane::overflow_affordance_label(
        area,
        cores_overflow(&layout, cursor_pos),
        Style::default().fg(label_color()),
    ) {
        chrome.labels.push(label);
    }
    sync_cpu_pane_state(&mut pane.viewport, inner, &layout);
    pane.set_row_rects(row_rects);
}

fn render_cpu_status(
    frame: &mut Frame,
    inner: Rect,
    pane: &mut CpuPane,
    message: impl Into<Text<'static>>,
) {
    pane.viewport.clear_surface();
    pane.clear_row_rects();
    frame.render_widget(
        Paragraph::new(message.into()).style(Style::default().fg(label_color())),
        inner,
    );
}

/// Keep the core cursor as the pager anchor when it is inside the core band.
/// Use the band offset when the cursor is on a pinned row.
fn cores_overflow(layout: &CpuPanelLayout, cursor_pos: usize) -> ViewportOverflow {
    let band_cursor = cursor_pos
        .checked_sub(CPU_PINNED_HEAD_ROWS)
        .filter(|local| *local < layout.core_count)
        .unwrap_or(layout.band_offset);
    ViewportOverflow::new(
        layout.core_count,
        layout.band_offset,
        layout.band_visible().max(1),
        band_cursor,
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::Context;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Position;
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    use tui_pane::ColorMode;
    #[cfg(target_os = "macos")]
    use tui_pane::CoreCluster;
    use tui_pane::CpuBreakdown;
    use tui_pane::CpuCoreUsage;
    use tui_pane::CpuMonitor;
    use tui_pane::CpuUsage;
    use tui_pane::GpuUsage;
    use tui_pane::Hittable;
    use tui_pane::PaneBorders;
    use tui_pane::PaneFocusState;
    use tui_pane::PaneFrameChrome;
    use tui_pane::text_default;

    #[cfg(target_os = "macos")]
    use super::CoreClusterLabel;
    use super::CpuMonitorSlot;
    use super::CpuPane;
    use super::CpuSamplePhase;
    use super::cpu_bar_line;
    #[cfg(target_os = "macos")]
    use super::gpu_core_count_line;
    use super::gpu_metric_line;
    use super::render_cpu_sample_phase;
    use crate::channel;
    use crate::config::CpuConfig;
    use crate::tui::panes::PaneId;
    use crate::tui::panes::constants::CPU_CONTENT_WIDTH;
    use crate::tui::panes::constants::CPU_PANE_WIDTH;
    use crate::tui::startup_services::StartupServices;

    const CPU_AWAITING_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores    16 │|
|│ Sampling…       │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";

    const CPU_SAMPLED_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores     8 │|
|│ Total       37% │|
|│ 1 ███       42% │|
|│ 2 █         17% │|
|│ 3 ███████   88% │|
|│ 4            0% │|
|│ 5 ████████ 100% │|
|│ 6 █          1% │|
|├─────────────────┤|
|│ System      12% │|
|│ User        25% │|
|│ Idle        63% │|
|├─────────────────┤|
|│ GPU unavailable │|
|└────1 of 2 ▼─────┘|
";

    #[cfg(target_os = "macos")]
    const CPU_PARTIAL_GPU_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ CPU cores     1 │|
|│ Total       37% │|
|│ 1 ███       42% │|
|│                 │|
|│                 │|
|├─────────────────┤|
|│ System      12% │|
|│ User        25% │|
|│ Idle        63% │|
|├─────────────────┤|
|│ GPU cores     – │|
|│ Device      73% │|
|│ Renderer      – │|
|│ Tiler         – │|
|└─────────────────┘|
";

    const CPU_SUPPRESSED_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ Monitoring off  │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";

    const CPU_UNAVAILABLE_SHOT: &str = r"|┌ CPU / GPU ──────┐|
|│ Unavailable     │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|│                 │|
|└─────────────────┘|
";

    fn quiet_pane() -> CpuPane {
        CpuPane::new(&CpuConfig::default(), StartupServices::quiet_unit_test())
    }

    #[test]
    fn selected_cpu_labels_use_selection_ink_on_both_fills() -> anyhow::Result<()> {
        let _theme = crate::tui::test_support::ThemeOverride::install(
            crate::tui::test_support::shipped_dark_theme()?,
        );
        for focus in [PaneFocusState::Active, PaneFocusState::Remembered] {
            let mut pane = quiet_pane();
            pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
            pane.focus.pane_focus_state = focus;
            let mut terminal = Terminal::new(TestBackend::new(30, 20))?;
            terminal.draw(|frame| {
                let area = frame.area();
                render_cpu_sample_phase(
                    frame,
                    tui_pane::frame_inner(area),
                    area,
                    &mut pane,
                    &CpuConfig::default(),
                    &mut PaneFrameChrome::default(),
                    ColorMode::Colored,
                );
            })?;
            let buffer = terminal.backend().buffer();
            let failures = crate::tui::test_support::contrast_failures(
                buffer,
                &["CPU cores"],
                "selected CPU label",
            );
            assert!(failures.is_empty(), "{}", failures.join("\n"));
            let (_, y) = crate::tui::test_support::position(buffer, "CPU cores")?;
            for x in 1..29 {
                assert_eq!(buffer[(x, y)].fg, ratatui::style::Color::Rgb(255, 255, 255));
                assert_eq!(buffer[(x, y)].bg, buffer[(2, y)].bg);
            }
        }
        Ok(())
    }

    fn sampled_usage() -> CpuUsage {
        CpuUsage {
            total_percent: 37,
            cores:         vec![CpuCoreUsage {
                label:                               "CPU 1".to_string(),
                percent:                             42,
                #[cfg(target_os = "macos")]
                cluster:                             None,
            }],
            breakdown:     CpuBreakdown {
                system: 12,
                user:   25,
                idle:   63,
            },
            gpu:           GpuUsage::default(),
        }
    }

    fn draw(pane: &mut CpuPane) -> String {
        let mut terminal = Terminal::new(TestBackend::new(24, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_cpu_sample_phase(
                    frame,
                    tui_pane::frame_inner(area),
                    area,
                    pane,
                    &CpuConfig::default(),
                    &mut PaneFrameChrome::default(),
                    ColorMode::Colored,
                );
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn draw_buffer(pane: &mut CpuPane, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(CPU_PANE_WIDTH, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                let mut chrome = PaneFrameChrome::default();
                render_cpu_sample_phase(
                    frame,
                    tui_pane::frame_inner(area),
                    area,
                    pane,
                    &CpuConfig::default(),
                    &mut chrome,
                    ColorMode::Colored,
                );
                let pane_frame = tui_pane::PaneFrame::new(area);
                let mut grid = tui_pane::GridLines::new(area);
                for label in chrome.labels {
                    grid.add_label(pane_frame, label);
                }
                grid.render(
                    frame.buffer_mut(),
                    tui_pane::default_pane_chrome(ColorMode::Colored),
                    PaneBorders::Separate,
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn draw_rows(pane: &mut CpuPane, height: u16) -> Vec<String> {
        draw_buffer(pane, height)
            .content()
            .chunks(usize::from(CPU_PANE_WIDTH))
            .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
            .collect()
    }

    fn usage_with_cores(count: usize, percent: u8) -> CpuUsage {
        let mut usage = sampled_usage();
        usage.cores[0].percent = percent;
        usage.cores = vec![usage.cores[0].clone(); count];
        usage
    }

    #[test]
    fn overflowing_cores_keep_the_pager_in_the_bottom_border() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(usage_with_cores(16, 42));
        for cursor in [0, 17] {
            pane.viewport.set_pos(cursor);
            let rows = draw_rows(&mut pane, 16);
            let pagers: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.contains(" of ").then_some(index))
                .collect();
            assert_eq!(pagers.len(), 1, "one overflow pager: {rows:?}");
            let pager = pagers[0];
            assert!(!rows[pager].contains('%'), "pager covers a core: {rows:?}");
            assert_eq!(
                pager,
                rows.len() - 1,
                "pager uses the bottom border: {rows:?}"
            );
            assert!(
                pane.row_rects
                    .iter()
                    .all(|(rect, _)| usize::from(rect.y) != pager)
            );
            let core_rows = pane
                .row_rects
                .iter()
                .filter(|(_, row)| (2..18).contains(row));
            for (rect, _) in core_rows {
                assert!(
                    rows[usize::from(rect.y)].contains("42%"),
                    "core bar was covered: {rows:?}"
                );
            }
            if cursor == 17 {
                assert!(rows.iter().any(|row| row.trim_start().starts_with("16 ")));
            }
        }
    }

    #[test]
    fn core_pager_is_centered_in_the_bottom_border() {
        let mut pane = quiet_pane();
        for (cursor, label) in [(0, "1 of 2 ▼"), (9, "▲ 2 of 2")] {
            pane.sample_phase = CpuSamplePhase::Sampled(usage_with_cores(8, 42));
            pane.viewport.set_pos(cursor);
            let rows = draw_rows(&mut pane, 16);
            let pagers: Vec<_> = rows.iter().filter(|row| row.contains(" of ")).collect();
            assert_eq!(
                pagers.len(),
                1,
                "overflowing cores draw one pager: {rows:?}"
            );
            let pager = pagers[0];
            assert_eq!(pager.trim(), label, "{rows:?}");
            assert_eq!(Some(pager), rows.last(), "{rows:?}");
            assert_eq!(pager.find(label), Some(5), "{rows:?}");
        }
    }

    #[test]
    fn missing_gpu_data_uses_the_complete_sentence_case_label() {
        let mut pane = quiet_pane();
        for core_count in [1, 16] {
            pane.sample_phase = CpuSamplePhase::Sampled(usage_with_cores(core_count, 42));
            let rows = draw_rows(&mut pane, 16);
            let gpu_rows: Vec<_> = rows.iter().filter(|row| row.contains("GPU")).collect();
            assert_eq!(gpu_rows.len(), 1, "{rows:?}");
            assert_eq!(gpu_rows[0].trim(), "GPU unavailable", "{rows:?}");
            assert_eq!(gpu_rows[0].find("GPU"), Some(2), "{rows:?}");
            assert!(!rows.iter().any(|row| row.contains("n/a")), "{rows:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn partial_gpu_data_draws_dim_dashes_in_missing_value_columns() {
        let mut pane = quiet_pane();
        for gpu in [
            GpuUsage {
                device_percent: Some(73),
                ..GpuUsage::default()
            },
            GpuUsage {
                core_count:       Some(38),
                device_percent:   None,
                renderer_percent: Some(12),
                tiler_percent:    Some(7),
            },
        ] {
            let mut usage = sampled_usage();
            usage.gpu = gpu;
            pane.sample_phase = CpuSamplePhase::Sampled(usage);
            let buffer = draw_buffer(&mut pane, 16);
            let rows: Vec<String> = buffer
                .content()
                .chunks(usize::from(CPU_PANE_WIDTH))
                .map(|row| row.iter().map(ratatui::buffer::Cell::symbol).collect())
                .collect();
            for (label, missing) in [
                ("GPU cores", gpu.core_count.is_none()),
                ("Device", gpu.device_percent.is_none()),
                ("Renderer", gpu.renderer_percent.is_none()),
                ("Tiler", gpu.tiler_percent.is_none()),
            ] {
                let metric_rows: Vec<_> = (0..16_u16)
                    .filter(|row| rows[usize::from(*row)].contains(label))
                    .collect();
                assert_eq!(
                    metric_rows.len(),
                    1,
                    "missing or repeated {label}: {rows:?}"
                );
                let row = metric_rows[0];
                if missing {
                    assert_eq!(
                        rows[usize::from(row)].trim(),
                        format!("{label:<14}–"),
                        "{rows:?}"
                    );
                    let dash = &buffer[(16, row)];
                    assert_eq!(dash.symbol(), "–");
                    assert!(dash.modifier.contains(ratatui::style::Modifier::DIM));
                    assert!(
                        !buffer[(2, row)]
                            .modifier
                            .contains(ratatui::style::Modifier::DIM)
                    );
                } else {
                    assert!(!rows[usize::from(row)].contains('–'), "{rows:?}");
                }
            }
            assert!(!rows.iter().any(|row| row.contains("n/a")), "{rows:?}");
            assert!(
                !rows.iter().any(|row| row.contains("GPU unavailable")),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn every_positive_core_usage_draws_a_visible_bar_cell() {
        let mut pane = quiet_pane();
        for percent in [0, 1, 17, 100] {
            pane.sample_phase = CpuSamplePhase::Sampled(usage_with_cores(1, percent));
            let rows = draw_rows(&mut pane, 24);
            let row = &rows[3];
            assert!(
                row.trim_start().starts_with("1 "),
                "first core row: {rows:?}"
            );
            assert_eq!(
                row.contains('█'),
                percent > 0,
                "core at {percent}%: {row:?}"
            );
        }
    }

    #[test]
    fn core_count_label_uses_sentence_case_before_and_after_sampling() {
        let mut pane = quiet_pane();
        for phase in [
            CpuSamplePhase::AwaitingFirstSample { core_count: 8 },
            CpuSamplePhase::Sampled(usage_with_cores(8, 42)),
        ] {
            pane.sample_phase = phase;
            let rows = draw_rows(&mut pane, 24);
            assert_eq!(rows[1].trim(), "CPU cores     8", "{rows:?}");
        }
    }

    #[test]
    fn aggregate_cpu_usage_is_labeled_total() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
        let rows = draw_rows(&mut pane, 24);
        assert_eq!(rows[2].trim(), "Total       37%", "{rows:?}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_usage_keeps_the_device_label() {
        let mut pane = quiet_pane();
        let mut usage = sampled_usage();
        usage.gpu.device_percent = Some(73);
        pane.sample_phase = CpuSamplePhase::Sampled(usage);
        let rows = draw_rows(&mut pane, 24);
        assert_eq!(rows[2].trim(), "Total       37%", "{rows:?}");
        assert!(
            rows.iter().any(|row| row.trim() == "Device      73%"),
            "{rows:?}"
        );
    }

    #[test]
    fn system_percentage_has_readable_contrast_in_the_shipped_dark_theme() -> anyhow::Result<()> {
        let theme = crate::themes::builtins()
            .into_iter()
            .find(|variant| variant.id.as_str() == crate::constants::DEFAULT_DARK_THEME)
            .context("the shipped dark theme")?
            .theme;
        let background = theme.text.bg_focus.color;
        let _theme = crate::tui::test_support::ThemeOverride::install(theme);
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
        let mut terminal = Terminal::new(TestBackend::new(CPU_PANE_WIDTH, 24))?;
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_widget(
                ratatui::widgets::Block::new()
                    .style(ratatui::style::Style::default().bg(background)),
                area,
            );
            render_cpu_sample_phase(
                frame,
                tui_pane::frame_inner(area),
                area,
                &mut pane,
                &CpuConfig::default(),
                &mut PaneFrameChrome::default(),
                ColorMode::Colored,
            );
        })?;
        let failures = crate::tui::test_support::contrast_failures(
            terminal.backend().buffer(),
            &["12%"],
            "System percentage",
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }

    #[test]
    fn cpu_bars_keep_distinct_levels_without_color() -> anyhow::Result<()> {
        const CHILD_ENV: &str = "CARGO_PORT_CPU_NO_COLOR_CHILD";
        const TEST: &str = "cpu_bars_keep_distinct_levels_without_color";
        if std::env::var_os(CHILD_ENV).is_none() {
            let module = module_path!()
                .split_once("::")
                .context("the test module")?
                .1;
            let output = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", &format!("{module}::{TEST}")])
                .env(CHILD_ENV, "1")
                .env("NO_COLOR", "1")
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return Ok(());
        }
        let mut app =
            crate::tui::test_support::make_app_with_color_mode(&[], ColorMode::from_environment());
        let mut usage = usage_with_cores(2, 25);
        usage.cores[1].percent = 75;
        app.panes.cpu.sample_phase = CpuSamplePhase::Sampled(usage);
        app.ensure_visible_rows_cached();
        app.ensure_fit_widths_cached();
        let mut terminal = Terminal::new(TestBackend::new(160, 45))?;
        let frame = terminal.draw(|frame| crate::tui::render::ui(frame, &mut app))?;
        let area = app.panes.tiled_layout.area(PaneId::Cpu);
        let rows: Vec<String> = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| frame.buffer[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let low = rows
            .iter()
            .find(|row| row.contains("25%") && row.contains('█'))
            .context("the low utilization bar")?;
        let high = rows
            .iter()
            .find(|row| row.contains("75%") && row.contains('█'))
            .context("the high utilization bar")?;
        assert!(
            low.matches('█').count() < high.matches('█').count(),
            "{rows:?}"
        );
        assert!(frame.buffer.content.iter().all(|cell| {
            cell.fg == ratatui::style::Color::Reset && cell.bg == ratatui::style::Color::Reset
        }));
        Ok(())
    }

    #[test]
    fn sampled_totals_use_labels_without_colons() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
        let rows = draw_rows(&mut pane, 24);
        for expected in ["System      12%", "User        25%", "Idle        63%"] {
            assert!(
                rows.iter().any(|row| row.trim() == expected),
                "missing {expected:?}: {rows:?}"
            );
        }
    }

    #[test]
    fn absent_gpu_data_uses_one_row_and_returns_space_to_cores() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(usage_with_cores(16, 42));
        let rows = draw_rows(&mut pane, 16);
        assert_eq!(
            rows.iter()
                .filter(|row| row.contains("GPU unavailable"))
                .count(),
            1,
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.trim() == "GPU unavailable"),
            "{rows:?}"
        );
        assert_eq!(pane.viewport.len(), 22);
        let unavailable_core_rows = rows.iter().filter(|row| row.contains("42%")).count();
        assert_eq!(
            unavailable_core_rows, 6,
            "freed GPU rows must go to cores, with the pager in the border: {rows:?}"
        );
        #[cfg(target_os = "macos")]
        {
            let mut usage = usage_with_cores(16, 42);
            usage.gpu.core_count = Some(38);
            pane.sample_phase = CpuSamplePhase::Sampled(usage);
            let available = draw_rows(&mut pane, 16);
            assert_eq!(pane.viewport.len(), 25);
            assert_eq!(
                available.iter().filter(|row| row.contains("42%")).count() + 3,
                unavailable_core_rows
            );
        }
    }

    #[test]
    fn phase_status_text_shares_the_metric_labels_left_edge() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
        let rows = draw_rows(&mut pane, 24);
        let label_column = Some(2);
        assert_eq!(rows[1].find("CPU cores"), label_column);
        for (phase, word) in [
            (
                CpuSamplePhase::AwaitingFirstSample { core_count: 16 },
                "Sampling",
            ),
            (CpuSamplePhase::Suppressed, "Monitoring off"),
            (CpuSamplePhase::Unavailable, "Unavailable"),
        ] {
            pane.sample_phase = phase;
            let rows = draw_rows(&mut pane, 24);
            assert!(
                rows.iter().any(|row| row.find(word) == label_column),
                "status shifted: {rows:?}"
            );
        }
    }

    #[test]
    fn awaiting_sample_uses_a_single_cell_ellipsis() {
        let mut pane = quiet_pane();
        pane.sample_phase = CpuSamplePhase::AwaitingFirstSample { core_count: 16 };
        let rows = draw_rows(&mut pane, 24);
        assert!(rows.iter().any(|row| row.trim() == "Sampling…"), "{rows:?}");
        assert!(!rows.iter().any(|row| row.contains("...")));
    }

    #[test]
    fn cpu_phase_shots_match_the_framed_pane_at_its_fixed_width() {
        let mut pane = quiet_pane();
        let mut usage = usage_with_cores(8, 42);
        for (core, percent) in usage.cores.iter_mut().zip([42, 17, 88, 0, 100, 1, 25, 63]) {
            core.percent = percent;
        }
        for (phase, expected) in [
            (
                CpuSamplePhase::AwaitingFirstSample { core_count: 16 },
                CPU_AWAITING_SHOT,
            ),
            (CpuSamplePhase::Sampled(usage), CPU_SAMPLED_SHOT),
            (CpuSamplePhase::Suppressed, CPU_SUPPRESSED_SHOT),
            (CpuSamplePhase::Unavailable, CPU_UNAVAILABLE_SHOT),
            #[cfg(target_os = "macos")]
            (
                CpuSamplePhase::Sampled({
                    let mut usage = sampled_usage();
                    usage.gpu.device_percent = Some(73);
                    usage
                }),
                CPU_PARTIAL_GPU_SHOT,
            ),
        ] {
            pane.sample_phase = phase;
            let mut terminal = Terminal::new(TestBackend::new(CPU_PANE_WIDTH, 16)).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let pane_frame = tui_pane::PaneFrame::new(area);
                    let mut chrome = PaneFrameChrome::default();
                    render_cpu_sample_phase(
                        frame,
                        pane_frame.inner(),
                        area,
                        &mut pane,
                        &CpuConfig::default(),
                        &mut chrome,
                        ColorMode::Colored,
                    );
                    let mut grid = tui_pane::GridLines::new(area);
                    grid.add_titled(pane_frame, " CPU / GPU ");
                    for rule in chrome.rules {
                        grid.add_rule(pane_frame, rule);
                    }
                    for label in chrome.labels {
                        grid.add_label(pane_frame, label);
                    }
                    grid.render(
                        frame.buffer_mut(),
                        tui_pane::default_pane_chrome(ColorMode::Colored),
                        PaneBorders::Separate,
                    );
                })
                .unwrap();
            let mut shot = String::new();
            for row in terminal
                .backend()
                .buffer()
                .content()
                .chunks(usize::from(CPU_PANE_WIDTH))
            {
                shot.push('|');
                for cell in row {
                    shot.push_str(cell.symbol());
                }
                shot.push_str("|\n");
            }
            assert_eq!(shot, expected, "phase {:?}", pane.sample_phase());
        }
    }

    #[test]
    fn suppressed_monitor_stays_suppressed_and_reset_discards_old_rows() {
        let mut pane = quiet_pane();
        assert_eq!(pane.sample_phase(), &CpuSamplePhase::Suppressed);
        assert!(!pane.is_sampling());
        pane.tick();
        assert_eq!(pane.sample_phase(), &CpuSamplePhase::Suppressed);

        pane.sample_phase = CpuSamplePhase::Sampled(sampled_usage());
        assert!(draw(&mut pane).contains("37%"));
        assert_ne!(pane.row_rects, [] as [(ratatui::prelude::Rect, usize); 0]);
        pane.reset(&CpuConfig::default());
        assert_eq!(pane.sample_phase(), &CpuSamplePhase::Suppressed);
        assert_eq!(pane.row_rects, [] as [(ratatui::prelude::Rect, usize); 0]);
        let screen = draw(&mut pane);
        assert!(screen.contains(" Monitoring off"));
        assert!(!screen.contains('%'));
    }

    #[test]
    fn unsampled_phases_render_status_without_metrics_or_stale_hit_targets() {
        let mut pane = quiet_pane();
        for (phase, message) in [
            (
                CpuSamplePhase::AwaitingFirstSample { core_count: 8 },
                " Sampling…",
            ),
            (CpuSamplePhase::Suppressed, " Monitoring off"),
            (CpuSamplePhase::Unavailable, " Unavailable"),
        ] {
            pane.sample_phase = phase;
            pane.set_row_rects(vec![(Rect::new(1, 1, 10, 1), 1)]);
            let screen = draw(&mut pane);
            assert!(screen.contains(message));
            assert!(!screen.contains('%'));
            assert_eq!(pane.row_rects, [] as [(ratatui::prelude::Rect, usize); 0]);
            assert!(pane.hit_test_at(Position::new(1, 1)).is_none());
            if matches!(
                pane.sample_phase(),
                CpuSamplePhase::AwaitingFirstSample { .. }
            ) {
                assert!(screen.contains("CPU cores"));
                assert_eq!(pane.core_count(), 8);
            }
        }
    }

    #[test]
    fn every_sample_phase_renders_complete_lines_at_cpu_pane_width() {
        let mut pane = quiet_pane();
        let mut usage = sampled_usage();
        usage.cores = vec![usage.cores[0].clone(); 16];
        let mut core_rows = Vec::new();
        for (phase, expected_lines) in [
            (
                CpuSamplePhase::AwaitingFirstSample { core_count: 16 },
                &["CPU cores    16", "Sampling…"][..],
            ),
            (
                CpuSamplePhase::Sampled(usage),
                &["CPU cores    16", "Total       37%"][..],
            ),
            (CpuSamplePhase::Suppressed, &["Monitoring off"][..]),
            (CpuSamplePhase::Unavailable, &["Unavailable"][..]),
        ] {
            pane.sample_phase = phase;
            let rows = draw_rows(&mut pane, 24);
            if matches!(
                pane.sample_phase(),
                CpuSamplePhase::AwaitingFirstSample { .. } | CpuSamplePhase::Sampled(_)
            ) {
                core_rows.push(rows[1].clone());
            }
            for expected in expected_lines {
                assert!(
                    rows.iter().any(|row| row.trim() == *expected),
                    "missing complete line {expected:?} for {:?}: {rows:?}",
                    pane.sample_phase(),
                );
            }
        }
        assert_eq!(
            core_rows[0], core_rows[1],
            "first sample moved the core-count row"
        );
    }

    #[test]
    fn tick_reports_only_sample_phase_changes() -> Result<(), Box<dyn std::error::Error>> {
        let mut pane = quiet_pane();
        let (sender, samples) = channel::unbounded();
        pane.monitor = CpuMonitorSlot::Inert(samples);
        assert!(!pane.tick());
        sender.send(usage_with_cores(8, 42))?;
        assert!(pane.tick());
        sender.send(usage_with_cores(8, 42))?;
        assert!(!pane.tick());
        sender.send(usage_with_cores(8, 43))?;
        assert!(pane.tick());
        assert_eq!(
            pane.sample_phase(),
            &CpuSamplePhase::Sampled(usage_with_cores(8, 43))
        );
        assert!(!pane.tick());
        Ok(())
    }

    #[test]
    fn tick_receives_real_sample_and_retains_it_until_the_next_sample() {
        let mut pane = quiet_pane();
        let monitor = CpuMonitorSlot::Active(CpuMonitor::new(1));
        assert!(monitor.is_sampling());
        pane.sample_phase = monitor.initial_sample_phase();
        assert!(
            matches!(pane.sample_phase(), CpuSamplePhase::AwaitingFirstSample { core_count } if *core_count > 0)
        );
        // Readiness observes a sample without consuming it: tick is the sole drain.
        pane.monitor = monitor;
        let mut select = crossbeam_channel::Select::new();
        select.recv(pane.sample_rx());
        assert!(
            select.ready_timeout(Duration::from_secs(5)).is_ok(),
            "CPU sample ready"
        );
        drop(select);
        pane.tick();
        assert!(matches!(pane.sample_phase(), CpuSamplePhase::Sampled(_)));
        assert!(pane.core_count() > 0);
        assert!(!draw(&mut pane).contains("Sampling…"));

        // Disconnect sampling so a later tick has nothing new to replace the last real sample.
        let (_, samples) = channel::unbounded();
        pane.monitor = CpuMonitorSlot::Inert(samples);
        let previous = pane.core_count();
        pane.tick();
        assert!(matches!(pane.sample_phase(), CpuSamplePhase::Sampled(_)));
        assert_eq!(pane.core_count(), previous);
    }

    /// Use the default config for `cpu_bar_line`.
    /// Pass `CoreClusterLabel::Unmapped` on macOS so both platforms use the same bar assertions.
    fn bar_line_for_test(core_number: usize, number_width: usize, percent: u8) -> Line<'static> {
        cpu_bar_line(
            core_number,
            number_width,
            percent,
            #[cfg(target_os = "macos")]
            CoreClusterLabel::Unmapped,
            &CpuConfig::default(),
        )
    }

    #[test]
    fn cpu_filled_cells_use_background_and_readable_number_ink() -> anyhow::Result<()> {
        let _theme = crate::tui::test_support::ThemeOverride::install(
            crate::tui::test_support::shipped_dark_theme()?,
        );
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 3))?;
        terminal.draw(|frame| {
            for (y, percent) in [(0, 40), (1, 100), (2, 10)] {
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(bar_line_for_test(
                        usize::from(y) + 1,
                        1,
                        percent,
                    )),
                    Rect::new(0, y, 30, 1),
                );
            }
        })?;
        let buffer = terminal.backend().buffer();
        for y in 0..3 {
            let label = &buffer[(1, y)];
            let fill = &buffer[(3, y)];
            assert_eq!(
                fill.bg, label.bg,
                "bar fill must have a continuous background"
            );
            assert_ne!(fill.bg, ratatui::style::Color::Reset);
            assert_ne!(
                label.fg,
                tui_pane::text_default(),
                "bar labels need contrasting ink"
            );
        }
        let failures =
            crate::tui::test_support::contrast_failures(buffer, &["1", "2", "3"], "CPU labels");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }

    // cpu_bar_line spans: [space, number-on-filled, number-past-fill,
    // filled bar, empty bar, space, percent, space]. The number text
    // carries a one-cell margin before the bar's block glyphs.

    #[test]
    fn core_number_renders_as_text_on_the_filled_bar() {
        // `bar_line_for_test(12, 2, 35)` fills 4 of 10 cells: the two-column number and margin fit
        // entirely on shaded fill, leaving one block glyph in `line.spans[3]`.
        let line = bar_line_for_test(12, 2, 35);
        assert_eq!(line.spans[1].content, "12 ");
        assert_eq!(
            line.spans[1].style.fg,
            Some(crate::tui::theme_roles::cpu_bar_label_color())
        );
        assert!(line.spans[1].style.bg.is_some());
        assert_eq!(line.spans[2].content, "");
        assert_eq!(line.spans[3].content, "█");
    }

    #[test]
    fn low_usage_still_fills_beyond_the_core_number() {
        // Low usage fills the embedded number and its margin, plus one
        // visible block. It must not disappear behind the number.
        let line = bar_line_for_test(12, 2, 10);
        assert_eq!(line.spans[1].content, "12 ");
        assert_eq!(line.spans[2].content, "");
        assert_eq!(line.spans[2].style.fg, Some(text_default()));
        assert_eq!(line.spans[2].style.bg, None);
        assert_eq!(line.spans[3].content, "█");
    }

    #[test]
    fn single_digit_core_number_is_right_aligned() {
        let line = bar_line_for_test(3, 2, 0);
        assert_eq!(line.spans[1].content, "");
        assert_eq!(line.spans[2].content, " 3 ");
    }

    #[test]
    fn embedded_core_number_keeps_the_content_width() {
        for percent in [0, 10, 35, 100] {
            let line = bar_line_for_test(12, 2, percent);
            assert_eq!(line.width(), usize::from(CPU_CONTENT_WIDTH));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cluster_marker_follows_the_core_number() {
        let config = CpuConfig::default();
        let row = |core_cluster| {
            cpu_bar_line(12, 2, 35, core_cluster, &config)
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        assert!(row(CoreClusterLabel::Mapped(CoreCluster::Performance)).starts_with(" 12 P "));
        assert!(row(CoreClusterLabel::Mapped(CoreCluster::Efficiency)).starts_with(" 12 E "));
        // `CoreClusterLabel::Unmapped` keeps the one-cell margin before the bar glyphs.
        assert!(row(CoreClusterLabel::Unmapped).starts_with(" 12 █"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cluster_marker_keeps_the_content_width() {
        let config = CpuConfig::default();
        for core_cluster_label in [
            CoreClusterLabel::Mapped(CoreCluster::Performance),
            CoreClusterLabel::Mapped(CoreCluster::Efficiency),
            CoreClusterLabel::Unmapped,
        ] {
            let line = cpu_bar_line(12, 2, 35, core_cluster_label, &config);
            assert_eq!(line.width(), usize::from(CPU_CONTENT_WIDTH));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn gpu_rows_keep_the_content_width() {
        let config = CpuConfig::default();
        let rows = [
            gpu_core_count_line(Some(38), CPU_CONTENT_WIDTH),
            gpu_core_count_line(None, CPU_CONTENT_WIDTH),
            gpu_metric_line("Device", Some(100), &config, CPU_CONTENT_WIDTH),
            gpu_metric_line("Renderer", None, &config, CPU_CONTENT_WIDTH),
            gpu_metric_line("Tiler", Some(7), &config, CPU_CONTENT_WIDTH),
        ];

        for row in rows {
            assert_eq!(row.width(), usize::from(CPU_CONTENT_WIDTH));
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn gpu_rows_keep_the_content_width() {
        let config = CpuConfig::default();
        let rows = [
            gpu_metric_line("GPU", Some(100), &config, CPU_CONTENT_WIDTH),
            gpu_metric_line("GPU", None, &config, CPU_CONTENT_WIDTH),
        ];

        for row in rows {
            assert_eq!(row.width(), usize::from(CPU_CONTENT_WIDTH));
        }
    }
}
