use ratatui::layout::Alignment;
use ratatui::layout::Constraint;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::widgets::Cell;
use ratatui::widgets::Row;
use tui_pane::ColorMode;
use tui_pane::PaneFocusState;
use tui_pane::Viewport;
use tui_pane::label_color;
use tui_pane::text_default;
use tui_pane::title_color;
use unicode_width::UnicodeWidthStr;

use super::constants::LANG_COLUMN_GAP;
use super::constants::LANG_HEADERS;
use super::constants::LANG_ICON_WIDTH;
use super::constants::LANG_RIGHT_MARGIN;
use super::constants::LANG_SUBTOTAL_MARK;
use crate::project::LangEntry;
use crate::project::LanguageStats;
use crate::tui::panes::support;
use crate::tui::render;
use crate::tui::theme_roles;

pub(super) enum LangRenderEntry<'a> {
    Language(&'a LangEntry),
    Subtotal {
        entry:    &'a LangEntry,
        language: &'a str,
    },
}

/// The pane width that draws every language name whole.
pub(in crate::tui::panes) fn preferred_width(stats: &LanguageStats) -> u16 {
    let name_width = stats
        .entries
        .iter()
        .flat_map(|entry| {
            std::iter::once(entry.language.width()).chain(
                entry
                    .children
                    .iter()
                    .map(|child| LANG_SUBTOTAL_MARK.width() + child.language.width()),
            )
        })
        .max()
        .unwrap_or(0);
    let width = tui_pane::fixed_columns_width(&lang_table_widths(stats), LANG_COLUMN_GAP)
        + name_width
        + usize::from(LANG_RIGHT_MARGIN)
        + tui_pane::BLOCK_BORDER_WIDTH;
    u16::try_from(width)
        .unwrap_or(u16::MAX)
        .max(minimum_width())
}

/// Include the header and footer when the pane has data. Reserve one row for a message.
pub(in crate::tui::panes) fn inner_rows(language_rows: usize) -> u16 {
    if language_rows == 0 {
        return 1;
    }
    tui_pane::table_height(language_rows, 1, 1)
}

pub(in crate::tui::panes) fn minimum_width() -> u16 {
    let numeric = LANG_HEADERS
        .iter()
        .map(|header| header.width())
        .sum::<usize>();
    u16::try_from(
        numeric
            + "Languages".width()
            + usize::from(LANG_ICON_WIDTH)
            + LANG_HEADERS.len()
            + 1
            + tui_pane::BLOCK_BORDER_WIDTH,
    )
    .unwrap_or(u16::MAX)
}

pub(super) fn parent_position(stats: &LanguageStats, row: usize) -> Option<usize> {
    let mut start = 0;
    for (index, entry) in stats.entries.iter().enumerate() {
        start += 1 + entry.children.len();
        if row < start {
            return Some(index);
        }
    }
    None
}

fn lang_totals(stats: &LanguageStats) -> [usize; 5] {
    let files = stats.entries.iter().map(|entry| entry.files).sum();
    let code = stats.entries.iter().map(|entry| entry.code).sum();
    let comments = stats.entries.iter().map(|entry| entry.comments).sum();
    let blanks = stats.entries.iter().map(|entry| entry.blanks).sum();
    [files, code, comments, blanks, code + comments + blanks]
}

pub(super) fn lang_table_widths(stats: &LanguageStats) -> [Constraint; 7] {
    let totals = lang_totals(stats);
    let icon_width = stats
        .entries
        .iter()
        .map(|entry| support::language_icon(&entry.language).width())
        .max()
        .unwrap_or_else(|| support::language_icon("").width())
        + 1;
    std::array::from_fn(|index| match index {
        0 => Constraint::Length(u16::try_from(icon_width).unwrap_or(u16::MAX)),
        1 => Constraint::Fill(1),
        _ => Constraint::Length(
            u16::try_from(
                LANG_HEADERS[index - 2]
                    .width()
                    .max(totals[index - 2].to_string().width()),
            )
            .unwrap_or(u16::MAX),
        ),
    })
}

pub(super) fn lang_header_row() -> Row<'static> {
    let style = Style::default()
        .fg(theme_roles::column_header_color())
        .add_modifier(Modifier::BOLD);
    let mut cells = vec![Cell::from(""), Cell::from("")];
    cells.extend(LANG_HEADERS.map(|header| {
        Cell::from(ratatui::text::Line::from(header).alignment(Alignment::Right)).style(style)
    }));
    Row::new(cells)
}

pub(super) fn lang_footer_row(stats: &LanguageStats) -> Row<'static> {
    let number_bold_style = Style::default()
        .fg(title_color())
        .add_modifier(Modifier::BOLD);
    let data_bold_style = Style::default()
        .fg(text_default())
        .add_modifier(Modifier::BOLD);
    let [
        total_files,
        total_code,
        total_comments,
        total_blanks,
        grand_total,
    ] = lang_totals(stats);
    Row::new(vec![
        Cell::from(""),
        Cell::from("Total").style(data_bold_style),
        Cell::from(ratatui::text::Line::from(total_files.to_string()).alignment(Alignment::Right))
            .style(number_bold_style),
        Cell::from(ratatui::text::Line::from(total_code.to_string()).alignment(Alignment::Right))
            .style(data_bold_style),
        Cell::from(
            ratatui::text::Line::from(total_comments.to_string()).alignment(Alignment::Right),
        )
        .style(data_bold_style),
        Cell::from(ratatui::text::Line::from(total_blanks.to_string()).alignment(Alignment::Right))
            .style(data_bold_style),
        Cell::from(ratatui::text::Line::from(grand_total.to_string()).alignment(Alignment::Right))
            .style(number_bold_style),
    ])
}

fn lang_entry_row(render_entry: &LangRenderEntry<'_>, name_width: usize) -> Row<'static> {
    let (lang_entry, parent) = match render_entry {
        LangRenderEntry::Language(lang_entry) => (*lang_entry, None),
        LangRenderEntry::Subtotal {
            entry: lang_entry,
            language,
        } => (*lang_entry, Some(*language)),
    };
    let icon = if parent.is_none() {
        format!(" {}", support::language_icon(&lang_entry.language))
    } else {
        String::new()
    };
    let label = if parent.is_some() {
        format!("{LANG_SUBTOTAL_MARK}{}", lang_entry.language)
    } else {
        lang_entry.language.clone()
    };
    let name = render::truncate_with_ellipsis(&label, name_width, "\u{2026}");
    let total = lang_entry.code + lang_entry.comments + lang_entry.blanks;
    let is_subtotal = parent.is_some();
    let num_style = if is_subtotal {
        Style::default().fg(theme_roles::language_subtotal_color())
    } else {
        Style::default().fg(title_color())
    };
    let dim_style = if is_subtotal {
        Style::default().fg(theme_roles::language_subtotal_color())
    } else {
        Style::default().fg(label_color())
    };
    let data_style = if is_subtotal {
        num_style
    } else {
        Style::default().fg(text_default())
    };
    Row::new(vec![
        Cell::from(icon),
        Cell::from(name).style(dim_style),
        Cell::from(
            ratatui::text::Line::from(lang_entry.files.to_string()).alignment(Alignment::Right),
        )
        .style(num_style),
        Cell::from(
            ratatui::text::Line::from(lang_entry.code.to_string()).alignment(Alignment::Right),
        )
        .style(data_style),
        Cell::from(
            ratatui::text::Line::from(lang_entry.comments.to_string()).alignment(Alignment::Right),
        )
        .style(data_style),
        Cell::from(
            ratatui::text::Line::from(lang_entry.blanks.to_string()).alignment(Alignment::Right),
        )
        .style(data_style),
        Cell::from(ratatui::text::Line::from(total.to_string()).alignment(Alignment::Right))
            .style(num_style),
    ])
}

pub(super) fn flatten_lang_entries(stats: &LanguageStats) -> Vec<LangRenderEntry<'_>> {
    let mut rows = Vec::new();
    for entry in &stats.entries {
        rows.push(LangRenderEntry::Language(entry));
        rows.extend(
            entry
                .children
                .iter()
                .map(|child| LangRenderEntry::Subtotal {
                    entry:    child,
                    language: &entry.language,
                }),
        );
    }
    rows
}

pub(super) fn build_lang_rows(
    viewport: &Viewport,
    entries: &[LangRenderEntry<'_>],
    name_width: usize,
    focus: PaneFocusState,
    mode: ColorMode,
) -> Vec<Row<'static>> {
    entries
        .iter()
        .enumerate()
        .map(|(row_index, render_entry)| {
            lang_entry_row(render_entry, name_width)
                .style(tui_pane::selection_state(viewport, row_index, focus).overlay_style(mode))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_has_no_header_or_footer() {
        assert_eq!(inner_rows(0), 1);
        assert_eq!(inner_rows(1), 3);
    }
}
