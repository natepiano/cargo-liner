use ratatui::widgets::Widget;

use super::Buffer;
use super::CellReadout;
use super::CellReadoutInk;
use super::CellRowsReadout;
use super::Debug;
use super::GridLines;
use super::Line;
use super::PaneBorders;
use super::PaneChrome;
use super::PaneFrame;
use super::Paragraph;
use super::PieceName;
use super::Rect;
use super::Span;
use super::Style;
use super::SummaryFoot;
use super::SummaryFootDrawOutcome;
use super::TILE_NUMBER_INDENT;
use super::TileCells;
use super::TileContent;
use super::TileDemands;
use super::TileDrawing;
use super::TileGrid;
use super::TileGridContents;
use super::TileGrowth;
use super::content_area;
use super::default_pane_chrome;
use super::draw_clipped;
use super::draw_rows_readout;
use super::draw_rows_readout_after_foot;
use super::has_visible_body_row;
use super::measurements;
use super::prepare_grid;
use super::rows_readout_height;
use super::screen_ground;
use super::title_color;

/// Row demands and the widths used to measure them for one tile frame.
pub(in crate::tiles) struct TileMeasurements<'a, Id> {
    pub(in crate::tiles) demands: &'a TileDemands<Id>,
    pub(in crate::tiles) widths:  &'a [(TileContent<Id>, u16)],
}

impl<Id: Clone + Eq + Debug> TileMeasurements<'_, Id> {
    pub(super) fn rows(&self, content: &TileContent<Id>) -> usize {
        match content {
            TileContent::Summary => self.demands.summary,
            TileContent::Group(id) => self.demands.rows_for(id),
            TileContent::Empty(_) => 0,
        }
    }

    pub(super) fn width(&self, content: &TileContent<Id>) -> u16 {
        measurements::measured_width(self.widths, content)
    }
}

/// Draw `grid` into `area`, its columns laid out by `growth`, with
/// `cells` saying what goes in each cell.
///
/// Records the layout, asks `cells` for each cell's rows at the width
/// the cell will be drawn at, adds the readout row to each, and settles
/// the grid against that before drawing it. The summary cell carries
/// [`TileCells::summary_title`]; every other cell carries one group, or
/// stands empty with its number.
///
/// Contents go down first and the frame over the top of them, because a
/// border belongs to the grid rather than to either cell it divides:
/// neighbours share one line, and [`GridLines`] is what knows the glyph
/// each crossing wants. The summary title goes on through
/// [`GridLines::add_titled`] for the same reason: a border a cell shares
/// is drawn by the pass that owns it, so anything written there has to
/// go in with it.
pub fn draw_tile_grid<Id: Clone + Eq + Debug>(
    buffer: &mut Buffer,
    grid: &mut TileGrid<Id>,
    area: Rect,
    growth: TileGrowth,
    contents: TileGridContents,
    cells: &impl TileCells<Id>,
    mode: crate::ColorMode,
) {
    let prepared = prepare_grid(grid, area, growth, contents, cells);
    if prepared.drawing.pieces.is_empty() && prepared.drawing.column_bands.is_empty() {
        grid.record_painted_body(prepared.drawing, contents, Vec::new());
        return;
    }
    let frames = draw_placements(
        buffer,
        area,
        &prepared.drawing,
        &TileMeasurements {
            demands: &prepared.demands,
            widths:  &prepared.widths,
        },
        contents,
        cells,
        mode,
    );
    grid.record_painted_body(prepared.drawing, contents, frames);
}

/// Draw one grid snapshot: fixed column frames, then the cell pieces
/// moving inside them.
///
/// Every column band contributes its whole frame on every pass. A cell
/// piece contributes contents and lines only while at least one row of
/// its body is visible between its clip's frame rows, so an edge alone
/// cannot add a second line beside the column frame.
pub(in crate::tiles) fn draw_placements<Id: Clone + Eq + Debug>(
    buffer: &mut Buffer,
    area: Rect,
    drawing: &TileDrawing<Id>,
    measurements: &TileMeasurements<'_, Id>,
    contents: TileGridContents,
    cells: &impl TileCells<Id>,
    mode: crate::ColorMode,
) -> Vec<Rect> {
    // Painted solid only while the work is shown: the attract screen
    // draws over bare panes, and keeps the terminal's own background.
    let painted_ground = if contents == TileGridContents::Shown {
        screen_ground()
    } else {
        None
    };
    if let Some(ground) = painted_ground {
        buffer.set_style(area, Style::default().bg(ground));
    }
    let mut grid_lines = GridLines::new(area);
    let mut summary_frames = Vec::new();
    let mut painted_summary_frames = Vec::new();
    for &column in &drawing.column_bands {
        grid_lines.add(PaneFrame::new(column));
    }
    for piece in &drawing.pieces {
        let placement = &piece.placement;
        if !has_visible_body_row(placement.frame) {
            continue;
        }
        let draws_name = piece.name == PieceName::Shown;
        // Contents retain the pane's own motion; its clip is the shared
        // topology the border lattice follows.
        let line_frame =
            PaneFrame::new(placement.frame.clip()).with_focus(placement.frame.is_focused());
        let cell_rows = measurements.rows(&placement.content);
        // The width the demand above was measured at, which is read
        // off the layout as it stood before `sync` -- the readout
        // carries it beside the cell's own so a cell measured at one
        // width and drawn at another says so.
        let demand_width = measurements.width(&placement.content);
        let content_rows = cell_rows.saturating_sub(usize::from(rows_readout_height(demand_width)));
        if contents == TileGridContents::Shown {
            let summary_foot = match &placement.content {
                TileContent::Summary => cells.summary_foot(),
                TileContent::Group(_) | TileContent::Empty(_) => SummaryFoot::Empty,
            };
            draw_clipped(buffer, placement.frame, |buffer, inner| {
                let ground =
                    PaneChrome::paint_tile_ground(buffer, inner, placement.frame.is_focused());
                draw_cell_with_rows_readout(
                    buffer,
                    inner,
                    || {
                        CellRowsReadout::new(
                            cells.rows_readout(
                                &placement.content,
                                content_area(inner),
                                content_rows,
                            ),
                            content_rows,
                        )
                    },
                    demand_width,
                    &summary_foot,
                    CellReadout::for_content(cells, &placement.content, ground),
                    |buffer, inner| match &placement.content {
                        TileContent::Empty(number) if draws_name => {
                            draw_number(buffer, *number, inner);
                        },
                        TileContent::Empty(_) => {},
                        TileContent::Summary | TileContent::Group(_) => {
                            cells.draw(buffer, &placement.content, inner, ground);
                        },
                    },
                );
            });
        }
        match &placement.content {
            TileContent::Summary => {
                summary_frames.push(line_frame.rect());
                if draws_name {
                    grid_lines.add_titled(line_frame, cells.summary_title());
                } else {
                    grid_lines.add(line_frame);
                }
                if contents == TileGridContents::Shown {
                    painted_summary_frames.push(line_frame.rect());
                    for label in cells.summary_labels(line_frame.rect()) {
                        grid_lines.add_label(line_frame, label);
                    }
                }
            },
            // A group's title names what the cell holds, so it goes with
            // the contents.
            TileContent::Group(id) => match cells
                .group_title(id)
                .filter(|_| draws_name && contents == TileGridContents::Shown)
            {
                Some(title) => grid_lines.add_titled(line_frame, title),
                None => grid_lines.add(line_frame),
            },
            TileContent::Empty(_) => grid_lines.add(line_frame),
        }
    }
    for rect in summary_frames {
        grid_lines.open(rect);
    }
    // Neighbouring tiles meet on one line, so no cell belongs to a
    // single tile. Focus is the background tint under a tile's contents,
    // and lights the tile's border only where the screen is transparent
    // and no tint is painted.
    let chrome = default_pane_chrome(mode);
    let chrome = painted_ground.map_or(chrome, |ground| PaneChrome {
        inactive_border: chrome.inactive_border.bg(ground),
        ..chrome
    });
    grid_lines.render(buffer, chrome, PaneBorders::Shared);
    painted_summary_frames
}

/// Draw one cell's interior: its contents, then the readout along its
/// foot.
///
/// The readout's row is reserved before the contents go in, so `draw`
/// is handed the part of `inner` above it, and is not called at all
/// when that part is empty. [`TileContent::Empty`] never reaches `draw`:
/// its number is drawn here instead.
///
/// `rows` is what the contents ask for, the readout row not included,
/// and `measured_at` is the width they were measured at. The readout
/// writes `rows` green while the contents fit above it and red once
/// they do not, then the cell's own rows and columns, with
/// `measured_at` between them whenever it is not the cell's width.
pub fn draw_tile_cell<Id>(
    buffer: &mut Buffer,
    content: &TileContent<Id>,
    inner: Rect,
    rows: usize,
    measured_at: u16,
    draw: impl FnOnce(&mut Buffer, Rect),
) {
    draw_cell(
        buffer,
        inner,
        rows,
        measured_at,
        &SummaryFoot::Empty,
        CellReadoutInk::Unfaded,
        |buffer, inner| match content {
            TileContent::Empty(number) => draw_number(buffer, *number, inner),
            TileContent::Summary | TileContent::Group(_) => draw(buffer, inner),
        },
    );
}

/// Draw one cell with the app's summary foot sharing its readout row.
pub(super) fn draw_cell(
    buffer: &mut Buffer,
    inner: Rect,
    rows: usize,
    measured_at: u16,
    summary_foot: &SummaryFoot,
    readout: impl Into<CellReadout>,
    draw: impl FnOnce(&mut Buffer, Rect),
) {
    draw_cell_with_rows_readout(
        buffer,
        inner,
        || CellRowsReadout::count(rows),
        measured_at,
        summary_foot,
        readout,
        draw,
    );
}

/// Read the selected row after painting has resolved this allocation's surface.
fn draw_cell_with_rows_readout(
    buffer: &mut Buffer,
    inner: Rect,
    rows: impl FnOnce() -> CellRowsReadout,
    measured_at: u16,
    summary_foot: &SummaryFoot,
    readout: impl Into<CellReadout>,
    draw: impl FnOnce(&mut Buffer, Rect),
) {
    let CellReadout { extent, ink } = readout.into();
    let contents = content_area(inner);
    if !contents.is_empty() {
        draw(buffer, contents);
    }
    let rows = rows();
    let foot_draw_outcome = summary_foot.draw(buffer, inner, ink);
    match foot_draw_outcome {
        SummaryFootDrawOutcome::NotDrawn => {
            draw_rows_readout(buffer, inner, rows, measured_at, extent, ink);
        },
        SummaryFootDrawOutcome::DrawnWhole { width } => {
            draw_rows_readout_after_foot(buffer, inner, rows, measured_at, width, extent, ink);
        },
    }
}

/// A cell opened with `+` that no command has claimed: its number, on
/// the first row it has to give.
fn draw_number(buffer: &mut Buffer, number: usize, inner: Rect) {
    Paragraph::new(Line::from(vec![
        Span::raw(TILE_NUMBER_INDENT),
        Span::styled(number.to_string(), Style::default().fg(title_color())),
    ]))
    .render(Rect { height: 1, ..inner }, buffer);
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;
    use crate::ColorMode;
    use crate::PaneFocusState;
    use crate::TileDemand;
    use crate::TileFill;
    use crate::TileView;
    use crate::ToastActivation;
    use crate::ToastStyle;
    use crate::tiles::constants::COLUMN_FOOT_TEST_AREA;
    use crate::tiles::constants::COLUMN_FOOT_TEST_BODY_STEP;
    use crate::tiles::constants::COLUMN_FOOT_TEST_GROUP_COUNT;
    use crate::tiles::constants::COLUMN_FOOT_TEST_MIN_HEIGHT;
    use crate::tiles::constants::COLUMN_FOOT_TEST_SUMMARY_ROWS;
    use crate::tiles::constants::MIN_TILE_HEIGHT;
    use crate::tiles::constants::PROGRESS_SCALE;
    use crate::tiles::draw::tests::*;
    use crate::tiles::draw::*;

    struct ColumnFootCells;

    impl TileCells<u32> for ColumnFootCells {
        fn summary_title(&self) -> &'static str { "summary" }

        fn demands(&self, _: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            TileDemands {
                summary:       usize::from(COLUMN_FOOT_TEST_SUMMARY_ROWS),
                summary_width: 0,
                groups:        (1..=COLUMN_FOOT_TEST_GROUP_COUNT)
                    .map(|id| TileDemand {
                        id,
                        rows: usize::from(COLUMN_FOOT_TEST_SUMMARY_ROWS),
                    })
                    .collect(),
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            match content {
                TileContent::Empty(_) => 0,
                TileContent::Group(_) if area.height < COLUMN_FOOT_TEST_BODY_STEP => 0,
                TileContent::Summary | TileContent::Group(_) => {
                    area.height.min(COLUMN_FOOT_TEST_SUMMARY_ROWS)
                },
            }
        }

        fn draw(&self, buffer: &mut Buffer, content: &TileContent<u32>, inner: Rect, _: Color) {
            draw_stub_rows(buffer, inner, self.rows_drawn(content, inner));
        }
    }

    fn assert_lattice_background(buffer: &Buffer, area: Rect, expected: Color) {
        let mut lines = 0;
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let cell = &buffer[(x, y)];
                if is_lattice_glyph(cell.symbol()) {
                    lines += 1;
                    assert_eq!(cell.bg, expected, "line background at ({x}, {y})");
                }
            }
        }
        assert!(lines > 0, "the placements draw lattice lines");
    }

    /// One cell leaving between two residents in a single column.
    fn middle_departure(area: Rect) -> (TileGrid<u32>, TileGrowth) {
        let growth = TileGrowth {
            initial_rows:  4,
            fill:          TileFill::Redistribute,
            widen_summary: false,
        };
        let groups = |ids: &[u32]| TileDemands {
            summary:       0,
            summary_width: 0,
            groups:        ids.iter().map(|&id| TileDemand { id, rows: 1 }).collect(),
        };
        let mut grid = TileGrid::new();
        grid.set_layout(area, growth);
        grid.sync(&groups(&[7, 8, 9]), growth);
        grid.settle_for_test();
        grid.sync(&groups(&[7, 9]), growth);
        (grid, growth)
    }

    fn row_gap_failure(
        buffer: &Buffer,
        drawing: &TileDrawing<u32>,
        motion: &str,
        raw: u32,
    ) -> Option<String> {
        for &band in &drawing.column_bands {
            let bodies = drawing
                .placements()
                .filter(|placement| {
                    let clip = placement.frame.clip();
                    clip.left() == band.left() && clip.right() == band.right()
                })
                .filter_map(|placement| visible_body_rows(placement.frame))
                .collect::<Vec<_>>();
            if bodies.len() < 2 {
                continue;
            }
            let Some(first_body_row) = bodies.iter().map(|body| body.start).min() else {
                continue;
            };
            let Some(last_body_row) = bodies.iter().map(|body| body.end).max() else {
                continue;
            };
            let ground = screen_ground().unwrap_or(Color::Reset);
            for y in first_body_row..last_body_row {
                let interior = band.left().saturating_add(1)..band.right().saturating_sub(1);
                if !row_has_coverage(buffer, drawing, ground, interior, y) {
                    return Some(format!(
                        "{motion} at raw {raw} leaves row {y} bare between neighbouring cells"
                    ));
                }
            }
        }
        None
    }

    #[test]
    fn hidden_summary_paint_and_polls_keep_the_same_empty_drawing() {
        let area = Rect::new(0, 0, 80, 24);
        let cells = StubCells::new([1]);
        let (mut grid, _) = settled_grid(area, &cells);
        grid.set_view(TileView::Summary);
        grid.settle_for_test();
        let mut buffer = Buffer::empty(area);
        buffer.set_style(area, Style::default().bg(Color::Magenta));
        let previous = buffer.clone();
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            area,
            STAYING_GROWTH,
            TileGridContents::Hidden,
            &cells,
            ColorMode::Colored,
        );
        assert_eq!(buffer, previous, "hidden summary leaves the body unchanged");
        assert_eq!(grid.painted_summary_frames(), [] as [Rect; 0]);
        assert!(!grid.tick(), "poll uses the same hidden drawing as paint");
    }

    #[test]
    fn a_shifted_summary_returns_only_the_frame_its_buffer_paints()
    -> Result<(), Box<dyn std::error::Error>> {
        struct ToastFrameApp {
            framework: crate::Framework<Self>,
        }
        impl crate::AppContext for ToastFrameApp {
            type AppPaneId = ();
            type ToastAction = Infallible;
            fn framework(&self) -> &crate::Framework<Self> { &self.framework }
            fn framework_mut(&mut self) -> &mut crate::Framework<Self> { &mut self.framework }
        }
        let area = Rect::new(0, 0, 64, 24);
        let base = Rect::new(0, 1, 64, 8);
        let clip = Rect::new(0, 15, 64, 8);
        let drawing = TileDrawing {
            pieces:       vec![tile_piece(
                TileContent::Summary,
                PaneFrame::shifted(base, 14, clip),
                PieceName::Shown,
            )],
            column_bands: vec![],
        };
        let cells = StubCells::new([]);
        let widths = [(TileContent::Summary, 62)];
        let mut buffer = Buffer::empty(area);
        let frames = draw_placements(
            &mut buffer,
            area,
            &drawing,
            &TileMeasurements {
                demands: &cells.demands(&widths),
                widths:  &widths,
            },
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        assert_eq!(buffer[(0, 15)].symbol(), "┌");
        assert_ne!(buffer[(0, 1)].symbol(), "┌");
        assert_eq!(frames, vec![clip]);
        let mut toasts =
            crate::Toasts::<ToastFrameApp>::with_settings(crate::ToastSettings::from_table(
                &"[toasts]\nplacement = 'top_right'\nwidth = 24\n".parse()?,
            )?);
        toasts.push_persistent(
            "toast",
            "body",
            ToastStyle::Normal,
            ToastActivation::Informational,
            3,
        );
        let allowed = toasts.area_avoiding_frames(frame_inner(area), &frames);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(64, 24))?;
        terminal.draw(|frame| {
            *frame.buffer_mut() = buffer.clone();
            crate::Renderable::render(
                &mut toasts,
                frame,
                allowed,
                &crate::ToastsRenderCtx {
                    now:              std::time::Instant::now() + std::time::Duration::from_secs(1),
                    pane_focus_state: PaneFocusState::Inactive,
                },
            );
        })?;
        let card = toasts.hits()[0].card_rect;
        assert_eq!(terminal.backend().buffer()[(card.x, card.y)].symbol(), "┌");
        assert!(card.bottom() < clip.top());
        assert!(
            card.top() < base.bottom(),
            "the unshifted frame would exclude these rows"
        );
        for x in 0..64 {
            assert_eq!(terminal.backend().buffer()[(x, 21)], buffer[(x, 21)]);
        }
        let mut hidden = Buffer::empty(area);
        let frames = draw_placements(
            &mut hidden,
            area,
            &drawing,
            &TileMeasurements {
                demands: &cells.demands(&widths),
                widths:  &widths,
            },
            TileGridContents::Hidden,
            &cells,
            ColorMode::Colored,
        );
        assert_eq!(frames, []);
        Ok(())
    }

    #[test]
    fn a_summary_hiding_rows_beside_cells_keeps_the_cells() {
        let area = Rect::new(0, 0, 77, 40);
        let min_tile_height = 14;
        let cells = StubCells::demanding(50, (1..=5).map(|id| (id, 1)))
            .with_rows_drawn(TileContent::Summary, 50);
        let (grid, buffer) = settled_grid_in_view(area, &cells, TileView::Cells, min_tile_height);

        assert_eq!(grid.display(), GridDisplay::Cells);
        assert!(buffer_text(&buffer).contains("group body"));
    }

    #[test]
    fn summary_view_shows_the_summary_alone_while_cells_fit() {
        let area = Rect::new(0, 0, 200, 50);
        let cells = StubCells::new(1..=5);
        let (grid, buffer) = settled_grid_in_view(area, &cells, TileView::Summary, MIN_TILE_HEIGHT);

        assert_eq!(grid.display(), GridDisplay::SummaryAlone);
        assert!(!buffer_text(&buffer).contains("group body"));
    }

    #[test]
    fn cells_view_shows_cells_whenever_they_fit_at_the_floor() {
        let area = Rect::new(0, 0, 77, 40);
        let cells = StubCells::demanding(50, (1..=5).map(|id| (id, 1)))
            .with_rows_drawn(TileContent::Summary, 50);
        let (grid, buffer) = settled_grid_in_view(area, &cells, TileView::Cells, MIN_TILE_HEIGHT);

        assert_eq!(grid.display(), GridDisplay::Cells);
        assert!(buffer_text(&buffer).contains("group body"));
    }

    #[test]
    fn no_view_draws_a_cell_under_its_floor() {
        let growth = TileGrowth::default();
        let cells = StubCells::new([1, 2]);
        let large = Rect::new(0, 0, 100, 40);
        let narrow = Rect::new(0, 0, TEST_TILE_WIDTH - 1, 40);

        for view in [TileView::Summary, TileView::Cells] {
            let mut grid = TileGrid::new();
            grid.set_min_tile_width(TEST_TILE_WIDTH);
            grid.set_view(view);
            let mut buffer = Buffer::empty(large);
            draw_tile_grid(
                &mut buffer,
                &mut grid,
                large,
                growth,
                TileGridContents::Shown,
                &cells,
                ColorMode::Colored,
            );
            grid.settle_for_test();

            buffer = Buffer::empty(narrow);
            draw_tile_grid(
                &mut buffer,
                &mut grid,
                narrow,
                growth,
                TileGridContents::Shown,
                &cells,
                ColorMode::Colored,
            );

            assert_eq!(grid.display(), GridDisplay::SummaryAlone, "{view:?}");
            assert!(!buffer_text(&buffer).contains("group body"), "{view:?}");
        }
    }

    #[test]
    fn a_piece_in_flight_leaves_no_cell_unpainted() {
        crate::set_transparent_background(false);
        let area = Rect::new(0, 0, 60, 12);
        let middle_column = Rect::new(20, 0, 21, 12);
        let last_column = Rect::new(40, 0, 20, 12);
        let drawing = TileDrawing {
            pieces:       vec![
                tile_piece(
                    TileContent::Summary,
                    crate::PaneFrame::new(Rect::new(0, 0, 21, 12)),
                    PieceName::Shown,
                ),
                tile_piece(
                    TileContent::Group(7),
                    crate::PaneFrame::shifted(Rect::new(20, 0, 21, 7), -2, middle_column),
                    PieceName::Shown,
                ),
                tile_piece(
                    TileContent::Group(7),
                    crate::PaneFrame::shifted(Rect::new(40, 6, 20, 6), 3, last_column),
                    PieceName::Shown,
                ),
            ],
            column_bands: vec![Rect::new(0, 0, 21, 12), middle_column, last_column],
        };
        let demands = TileDemands {
            summary:       2,
            summary_width: 0,
            groups:        vec![TileDemand { id: 7, rows: 2 }],
        };
        let widths = [(TileContent::Summary, 19), (TileContent::Group(7), 19)];
        let cells = StubCells::new([7]);
        let mut buffer = Buffer::empty(area);

        draw_placements(
            &mut buffer,
            area,
            &drawing,
            &TileMeasurements {
                demands: &demands,
                widths:  &widths,
            },
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );

        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                assert_ne!(
                    buffer[(x, y)].bg,
                    Color::Reset,
                    "cell ({x}, {y}) is unpainted"
                );
            }
        }
    }

    #[test]
    fn a_line_over_an_overlapped_cell_sits_on_the_screen_ground() {
        crate::set_transparent_background(false);
        let area = Rect::new(0, 0, 20, 10);
        let drawing = TileDrawing {
            pieces:       vec![
                tile_piece(
                    TileContent::Group(7),
                    crate::PaneFrame::shifted(Rect::new(0, 5, 20, 5), -2, area),
                    PieceName::Shown,
                ),
                tile_piece(
                    TileContent::Group(8),
                    crate::PaneFrame::new(Rect::new(0, 0, 20, 6)),
                    PieceName::Shown,
                ),
            ],
            column_bands: vec![area],
        };
        let demands = TileDemands {
            summary:       0,
            summary_width: 0,
            groups:        vec![TileDemand { id: 7, rows: 2 }, TileDemand { id: 8, rows: 2 }],
        };
        let widths = [(TileContent::Group(7), 18), (TileContent::Group(8), 18)];
        let cells = StubCells::new([7, 8]);
        let draw = |contents| {
            let mut buffer = Buffer::empty(area);
            draw_placements(
                &mut buffer,
                area,
                &drawing,
                &TileMeasurements {
                    demands: &demands,
                    widths:  &widths,
                },
                contents,
                &cells,
                ColorMode::Colored,
            );
            buffer
        };

        let shown = draw(TileGridContents::Shown);
        let ground = screen_ground().unwrap_or(Color::Reset);
        assert_ne!(
            ground,
            Color::Reset,
            "the opaque screen has a painted ground"
        );
        assert_lattice_background(&shown, area, ground);

        let hidden = draw(TileGridContents::Hidden);
        assert_lattice_background(&hidden, area, Color::Reset);
    }

    #[test]
    fn an_arriving_piece_draws_no_line_until_it_has_a_row() {
        let area = Rect::new(0, 0, 6, 5);
        let rect = Rect::new(0, 0, 6, 3);
        let start_shift = i64::from(frame_inner(area).bottom())
            .saturating_sub(i64::from(frame_inner(rect).top()));
        let title = group_title(7);
        let mut saw_edge_only = false;
        let mut saw_body = false;

        for raw in 0..=PROGRESS_SCALE {
            let shift = start_shift.saturating_sub(
                start_shift.saturating_mul(i64::from(raw)) / i64::from(PROGRESS_SCALE),
            );
            let frame = PaneFrame::shifted(rect, i32::try_from(shift).unwrap_or(i32::MAX), area);
            let drawing = TileDrawing {
                pieces:       vec![tile_piece(TileContent::Group(7), frame, PieceName::Shown)],
                column_bands: vec![area],
            };

            let buffer = draw_motion_fixture(area, &drawing);
            let has_body = has_visible_body_row(frame);
            saw_edge_only |= !has_body;
            saw_body |= has_body;
            assert_eq!(
                buffer_text(&buffer).contains(&title),
                has_body,
                "arrival title visibility at raw {raw}; frame={frame:?}"
            );
            assert_eq!(
                doubled_line_failure(&buffer, area, "arrival", raw),
                None,
                "frame={frame:?}"
            );
        }

        assert!(saw_edge_only, "the arrival begins before its body enters");
        assert!(saw_body, "the arrival ends with a visible body row");
    }

    #[test]
    fn startup_cells_leave_no_line_before_their_first_row() {
        let growth = TileGrowth::default();
        let cells = ColumnFootCells;
        let mut grid = TileGrid::new();
        grid.set_view(TileView::Cells);
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        grid.set_min_tile_height(COLUMN_FOOT_TEST_MIN_HEIGHT);

        for _ in 0..COLUMN_FOOT_TEST_GROUP_COUNT {
            assert_column_foot_has_no_doubled_line(&mut grid, &cells, growth);
            grid.finish_motion_for_test();
        }
        assert_eq!(
            u32::try_from(
                grid.drawing_at(COLUMN_FOOT_TEST_AREA, growth, PROGRESS_SCALE)
                    .pieces
                    .len()
            ),
            Ok(COLUMN_FOOT_TEST_GROUP_COUNT + 1),
            "startup draws every admitted cell"
        );
    }

    /// An entering tile may extend below the terminal while its title is already visible.
    #[test]
    fn an_entering_tile_keeps_its_title_on_the_last_terminal_row() {
        let area = Rect::new(0, 0, 18, 5);
        let drawing = TileDrawing {
            pieces:       vec![tile_piece(
                TileContent::Group(7),
                PaneFrame::shifted(Rect::new(0, 0, 18, 4), 4, Rect::new(0, 4, 18, 6)),
                PieceName::Shown,
            )],
            column_bands: vec![area],
        };
        let mut buffer = Buffer::empty(area);
        draw_placements(
            &mut buffer,
            area,
            &drawing,
            &TileMeasurements {
                demands: &title_demands(&[7]),
                widths:  &[(TileContent::Group(7), 16)],
            },
            TileGridContents::Shown,
            &SegmentedTitleCells,
            ColorMode::Colored,
        );

        assert!(buffer_line(&buffer, 4).contains("worker · impl"));
        assert_eq!(buffer[(1, 4)].fg, Color::Blue);
        assert_eq!(buffer[(8, 4)].fg, Color::Yellow);
        assert_eq!(buffer_text(&buffer).matches("worker · impl").count(), 1);
    }

    #[test]
    fn content_glyphs_do_not_cover_ground_only_rows() {
        let (buffer, drawing) = ground_only_row_fixture();
        let failure = row_gap_failure(&buffer, &drawing, "fixture", 0);
        assert!(
            failure.is_some_and(|failure| failure.contains("row 4")),
            "the content glyph must not hide the ground-only row"
        );
    }

    #[test]
    fn a_collapsing_cell_leaves_no_ground_only_row_between_neighbours() {
        crate::set_transparent_background(false);
        crate::set_focused_pane_tint(true);
        let area = Rect::new(0, 0, 60, 18);
        let mut failures = Vec::new();
        for (motion, grid, growth) in [
            {
                let (grid, growth) = column_transition(area, true);
                ("middle arrival", grid, growth)
            },
            {
                let (grid, growth) = middle_departure(area);
                ("middle departure", grid, growth)
            },
        ] {
            for raw in motion_snapshots() {
                let drawing = grid.drawing_at(area, growth, raw);
                let buffer = draw_motion_fixture(area, &drawing);
                if let Some(failure) = row_gap_failure(&buffer, &drawing, motion, raw) {
                    let frames: Vec<_> = drawing
                        .placements()
                        .map(|placement| (&placement.content, placement.frame))
                        .collect();
                    failures.push(format!("{failure}; frames={frames:?}"));
                    break;
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn a_grid_too_wide_for_its_window_draws_the_summary_alone() {
        let growth = TileGrowth {
            initial_rows:  1,
            fill:          TileFill::Redistribute,
            widen_summary: false,
        };
        let cells = StubCells::new(1..=8);
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        let mut wide = Buffer::empty(TITLE_AREA);
        draw_tile_grid(
            &mut wide,
            &mut grid,
            TITLE_AREA,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        grid.settle_for_test();

        // No core-width tile fits below the configured tile floor.
        let area = Rect::new(0, 0, TEST_TILE_WIDTH - 1, TITLE_AREA.height);
        let mut buffer = Buffer::empty(area);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            area,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );

        let text = buffer_text(&buffer);
        assert!(buffer_line(&buffer, 0).contains("summary"));
        assert!(text.contains("table body"));
        assert!(!text.contains("group body"));
        for y in 1..area.bottom() - 1 {
            for x in 1..area.right() - 1 {
                assert!(
                    !is_lattice_glyph(buffer[(x, y)].symbol()),
                    "summary-only frame has an interior divider at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn a_widened_summary_has_no_interior_band_divider() {
        let growth = TileGrowth {
            initial_rows:  4,
            fill:          TileFill::Redistribute,
            widen_summary: true,
        };
        let mut cells = StubCells::new(1..=5);
        cells.demands.summary_width = 120;
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        let mut buffer = Buffer::empty(TITLE_AREA);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            TITLE_AREA,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        grid.settle_for_test();
        buffer = Buffer::empty(TITLE_AREA);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            TITLE_AREA,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );

        let drawing = grid.drawing_at(TITLE_AREA, growth, PROGRESS_SCALE);
        assert_eq!(drawing.column_bands.len(), 2);
        let summary = drawing
            .placements()
            .find(|piece| piece.content == TileContent::Summary);
        assert!(summary.is_some(), "the summary is drawn");
        let Some(summary) = summary.map(|piece| piece.frame.clip()) else {
            return;
        };
        assert!(summary.width > drawing.column_bands[0].width);
        let inner = frame_inner(summary);
        for y in inner.top()..inner.bottom() {
            for x in inner.left()..inner.right() {
                assert!(
                    !is_lattice_glyph(buffer[(x, y)].symbol()),
                    "widened summary has an interior divider at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn the_cells_stand_settled_in_the_first_frame_that_holds_them() {
        let growth = TileGrowth {
            initial_rows:  1,
            fill:          TileFill::Redistribute,
            widen_summary: false,
        };
        let cells = StubCells::new(1..=8);
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        let mut buffer = Buffer::empty(TITLE_AREA);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            TITLE_AREA,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        grid.settle_for_test();
        let narrow = Rect::new(0, 0, 100, TITLE_AREA.height);
        buffer = Buffer::empty(narrow);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            narrow,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );

        buffer = Buffer::empty(TITLE_AREA);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            TITLE_AREA,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        let start = grid.drawing_at(TITLE_AREA, growth, 0);
        let finish = grid.drawing_at(TITLE_AREA, growth, PROGRESS_SCALE);
        let frames = |drawing: TileDrawing<u32>| {
            drawing
                .pieces
                .into_iter()
                .map(|piece| {
                    (
                        piece.placement.content,
                        piece.placement.frame.rect(),
                        piece.placement.frame.clip(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(frames(start), frames(finish));
        assert!(buffer_text(&buffer).contains("group body"));
    }

    #[test]
    fn a_hidden_grid_too_small_draws_nothing() {
        let area = Rect::new(0, 0, TEST_TILE_WIDTH - 1, TITLE_AREA.height);
        let cells = StubCells::new([1]).with_summary_foot(SummaryFoot::Text(Line::raw(FOOT_TEXT)));
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        let mut buffer = Buffer::empty(area);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            area,
            TileGrowth::default(),
            TileGridContents::Hidden,
            &cells,
            ColorMode::Colored,
        );

        assert_eq!(buffer_text(&buffer).trim(), "");
    }
}
