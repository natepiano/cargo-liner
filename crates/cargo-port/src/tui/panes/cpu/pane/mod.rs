#[cfg(test)]
mod constants;
mod core_usage_bar;
mod cpu_pane;
mod gpu_metric;

pub use cpu_pane::CpuPane;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use tui_pane::label_color;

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
