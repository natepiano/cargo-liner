use std::error::Error;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::text::Span;

use super::StatusLineItems;
use super::render_sections;
use super::status_line_note_spans;
use crate::ColorMode;
use crate::ScanIndicator;
use crate::ShortcutState;
use crate::StatusLine;
use crate::StatusLineNote;
use crate::bar::BarPalette;
use crate::bar::constants::CPU_LABEL;
use crate::bar::constants::DISK_READ_LABEL;
use crate::bar::support;

#[test]
fn a_version_note_keeps_whole_hint_groups_with_the_default_policy() -> Result<(), Box<dyn Error>> {
    let notes = [StatusLineNote {
        label: "cargo-tile ".into(),
        value: "<version>".into(),
    }];
    let status = StatusLine::<crate::GlobalAction>::new(0, ScanIndicator::Hidden, &notes, &[]);
    for mode in [ColorMode::Colored, ColorMode::NoColor] {
        for centered in [false, true] {
            let mut terminal = Terminal::new(TestBackend::new(60, 1))?;
            let palette = BarPalette::default();
            let mut hints = Vec::new();
            for (key, label) in [("↑/↓", "nav"), ("=/-", "all"), ("tab", "pane")] {
                support::push_hint(&mut hints, key, label, ShortcutState::Enabled, &palette);
            }
            let mut globals = Vec::new();
            support::push_hint(
                &mut globals,
                "?",
                "shortcuts",
                ShortcutState::Enabled,
                &palette,
            );
            let (navigation, center) = if centered {
                (Vec::new(), hints)
            } else {
                (hints, Vec::new())
            };
            terminal.draw(|frame| {
                render_sections(
                    frame,
                    Rect::new(0, 0, 60, 1),
                    &palette,
                    StatusLineItems {
                        uptime: vec![Span::raw(" Uptime: 0s ")],
                        disk_reads: Vec::new(),
                        navigation,
                        center,
                        notes: vec![status_line_note_spans(status.notes, &palette)],
                        globals,
                        with_hints: Vec::new(),
                    },
                );
                mode.clear_colors(frame.buffer_mut());
            })?;
            let row: String = (0..60)
                .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
                .collect();
            assert!(row.starts_with(" Uptime: 0s "), "{row:?}");
            assert!(row.contains("cargo-tile <version>"), "{row:?}");
            assert!(row.contains("? shortcuts"), "{row:?}");
            for hint in ["↑/↓ nav", "=/- all", "tab pane"] {
                assert!(
                    !row.contains(hint),
                    "{mode:?}, centered={centered}: {row:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn rows_without_notes_draw_navigation_and_center_hints_only_as_whole_groups()
-> Result<(), Box<dyn Error>> {
    for mode in [ColorMode::Colored, ColorMode::NoColor] {
        for width in [40, 80] {
            for centered in [false, true] {
                let mut terminal = Terminal::new(TestBackend::new(width, 1))?;
                let palette = BarPalette::default();
                let mut hints = Vec::new();
                for (key, label) in [("↑/↓", "nav"), ("=/-", "all"), ("tab", "pane")] {
                    support::push_hint(&mut hints, key, label, ShortcutState::Enabled, &palette);
                }
                let mut globals = Vec::new();
                support::push_hint(
                    &mut globals,
                    "?",
                    "shortcuts",
                    ShortcutState::Enabled,
                    &palette,
                );
                let (navigation, center) = if centered {
                    (Vec::new(), hints)
                } else {
                    (hints, Vec::new())
                };
                terminal.draw(|frame| {
                    render_sections(
                        frame,
                        Rect::new(0, 0, width, 1),
                        &palette,
                        StatusLineItems {
                            uptime: vec![Span::raw(" Uptime: 13s ")],
                            disk_reads: Vec::new(),
                            navigation,
                            center,
                            notes: Vec::new(),
                            globals,
                            with_hints: Vec::new(),
                        },
                    );
                    mode.clear_colors(frame.buffer_mut());
                })?;
                let row: String = (0..width)
                    .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
                    .collect();
                assert!(row.starts_with(" Uptime: 13s "), "{row:?}");
                assert!(row.contains("? shortcuts"), "{row:?}");
                if width == 40 {
                    for hint in ["↑/↓ nav", "=/- all", "tab pane"] {
                        assert!(
                            !row.contains(hint),
                            "{mode:?}, centered={centered}: {row:?}"
                        );
                    }
                } else {
                    assert!(row.contains("↑/↓ nav   =/- all   tab pane"), "{row:?}");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn reads_per_second_stays_after_cpu_while_a_scan_runs_at_one_hundred_columns_or_more()
-> Result<(), Box<dyn Error>> {
    let palette = BarPalette::default();
    let cpu = format!("{CPU_LABEL}447% ");
    let disk_reads = format!("{DISK_READ_LABEL}77 MB ");
    let note = "Disk cache: 10 GiB - hit rate 37.53 %";
    let mut navigation = Vec::new();
    for (key, label) in [("↑/↓", "nav"), ("=/-", "all"), ("tab", "pane")] {
        support::push_hint(
            &mut navigation,
            key,
            label,
            ShortcutState::Enabled,
            &palette,
        );
    }
    let mut globals = Vec::new();
    support::push_hint(
        &mut globals,
        "?",
        "shortcuts",
        ShortcutState::Enabled,
        &palette,
    );
    for width in [100, 120] {
        let mut terminal = Terminal::new(TestBackend::new(width, 1))?;
        terminal.draw(|frame| {
            render_sections(
                frame,
                Rect::new(0, 0, width, 1),
                &palette,
                StatusLineItems {
                    uptime:     vec![
                        Span::raw(" ⟳ scanning… "),
                        Span::raw(" Uptime: 5s "),
                        Span::raw(cpu.clone()),
                    ],
                    disk_reads: vec![Span::raw(disk_reads.clone())],
                    navigation: navigation.clone(),
                    center:     Vec::new(),
                    notes:      vec![vec![Span::raw(format!(" {note} "))]],
                    globals:    globals.clone(),
                    with_hints: Vec::new(),
                },
            );
        })?;
        let row: String = (0..width)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect();
        assert!(
            row.contains(&format!("{cpu}{disk_reads}")),
            "{width}: {row:?}"
        );
        assert!(row.contains("? shortcuts"), "{width}: {row:?}");
        if width == 120 {
            assert!(row.contains(note), "{width}: {row:?}");
        } else {
            assert!(!row.contains(note), "{width}: {row:?}");
        }
    }
    Ok(())
}
