use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
#[cfg(target_os = "macos")]
use tui_pane::text_default;
use tui_pane::value_span_line;

use crate::config::CpuConfig;

/// Availability of one metric reported by the GPU monitor.
enum GpuMetric<T> {
    Available(T),
    Missing,
}

impl<T> From<Option<T>> for GpuMetric<T> {
    fn from(value: Option<T>) -> Self { value.map_or_else(|| Self::Missing, Self::Available) }
}

/// Single-line GPU percent row. Missing metrics keep their label and show
/// a dim en dash in the value column.
pub(super) fn gpu_metric_line(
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
pub(super) fn gpu_core_count_line(core_count: Option<u16>, width: u16) -> Line<'static> {
    let value = match GpuMetric::from(core_count) {
        GpuMetric::Missing => Span::styled("–", Style::default().add_modifier(Modifier::DIM)),
        GpuMetric::Available(core_count) => {
            Span::styled(core_count.to_string(), Style::default().fg(text_default()))
        },
    };
    value_span_line("GPU cores", value, width)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::gpu_core_count_line;
    use super::gpu_metric_line;
    use crate::config::CpuConfig;
    use crate::tui::panes::constants::CPU_CONTENT_WIDTH;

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
