use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use tui_pane::ColorMode;
use tui_pane::CpuUsage;
use tui_pane::PaneFocusState;
use tui_pane::Viewport;
use tui_pane::accent_color;
use tui_pane::error_color;
use tui_pane::text_default;
use tui_pane::value_line;
use tui_pane::warning_color;

use super::core_usage_bar;
#[cfg(target_os = "macos")]
use super::core_usage_bar::CoreClusterLabel;
use super::gpu_metric;
use crate::config::CpuConfig;
use crate::tui::panes::cpu::panel_layout::CpuPanelLayout;
use crate::tui::panes::cpu::panel_layout::GpuRows;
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

#[derive(Clone, Copy)]
struct BreakdownRowSpec<'a> {
    area:        Rect,
    logical_row: usize,
    label:       &'a str,
    percent:     u8,
    color:       Color,
}

pub(super) struct CpuRowSelection<'a> {
    pub(super) viewport:   &'a Viewport,
    pub(super) focus:      PaneFocusState,
    pub(super) color_mode: ColorMode,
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

/// Pinned `CPU cores` head row: the live CPU core count.
pub(super) fn cpu_core_count_line(core_count: usize, width: u16) -> Line<'static> {
    value_line("CPU cores", core_count.to_string(), text_default(), width)
}

/// Pinned `Total` head row: aggregate CPU utilization.
fn total_line(percent: u8, width: u16) -> Line<'static> {
    value_line("Total", format!("{percent:>3}%"), text_default(), width)
}

/// System / user / idle breakdown row: a label in label color with the
/// percent right-aligned in its fixed `color`.
fn metric_line(label: &str, percent: u8, color: Color, width: u16) -> Line<'static> {
    value_line(label, format!("{percent:>3}%"), color, width)
}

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
            Paragraph::new(core_usage_bar::cpu_bar_line(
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
        gpu_metric::gpu_core_count_line(gpu.core_count, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuDevice,
        gpu_row(1),
        gpu_metric::gpu_metric_line("Device", gpu.device_percent, cpu_cfg, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuRenderer,
        gpu_row(2),
        gpu_metric::gpu_metric_line("Renderer", gpu.renderer_percent, cpu_cfg, layout.gpu.width),
    );
    render(
        CpuSelectableRow::GpuTiler,
        gpu_row(3),
        gpu_metric::gpu_metric_line("Tiler", gpu.tiler_percent, cpu_cfg, layout.gpu.width),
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
        Paragraph::new(gpu_metric::gpu_metric_line(
            "GPU",
            usage.gpu.device_percent,
            cpu_cfg,
            layout.gpu.width,
        )),
    );
}

pub(super) fn render_cpu_metric_rows(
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
