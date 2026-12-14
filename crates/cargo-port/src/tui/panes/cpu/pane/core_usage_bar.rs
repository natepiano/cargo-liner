use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
#[cfg(target_os = "macos")]
use tui_pane::CoreCluster;
use tui_pane::text_default;

use crate::config::CpuConfig;
use crate::tui::panes::constants::CPU_BAR_WIDTH;
use crate::tui::theme_roles;

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
pub(super) enum CoreClusterLabel {
    Unmapped,
    Mapped(CoreCluster),
}

#[cfg(target_os = "macos")]
impl From<Option<CoreCluster>> for CoreClusterLabel {
    fn from(cluster: Option<CoreCluster>) -> Self { cluster.map_or(Self::Unmapped, Self::Mapped) }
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
pub(super) fn cpu_bar_line(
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

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;
    use ratatui::text::Line;
    #[cfg(target_os = "macos")]
    use tui_pane::CoreCluster;
    use tui_pane::text_default;

    #[cfg(target_os = "macos")]
    use super::CoreClusterLabel;
    use super::cpu_bar_line;
    use crate::config::CpuConfig;
    use crate::tui::panes::constants::CPU_CONTENT_WIDTH;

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
}
