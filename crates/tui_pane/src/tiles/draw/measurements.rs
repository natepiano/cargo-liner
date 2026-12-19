use super::Debug;
use super::GridDisplay;
use super::PaneFrame;
use super::Rect;
use super::TileCells;
use super::TileContent;
use super::TileDemands;
use super::TileDrawing;
use super::TileGrid;
use super::TileGridContents;
use super::TileGrowth;
use super::frame_inner;
use super::rows_readout_height;
use crate::tiles::grid::ColumnPreparation;

pub(super) struct PreparedGrid<Id> {
    pub(super) drawing: TileDrawing<Id>,
    pub(super) widths:  Vec<(TileContent<Id>, u16)>,
    pub(super) demands: TileDemands<Id>,
}

/// The grid keeps its next layout ready while an expanded cell covers it.
pub(in crate::tiles) fn prepare_covered_grid<Id: Clone + Eq + Debug>(
    grid: &mut TileGrid<Id>,
    area: Rect,
    growth: TileGrowth,
    cells: &impl TileCells<Id>,
) {
    let prepared = prepare_grid(grid, area, growth, TileGridContents::Shown, cells);
    let frames = prepared
        .drawing
        .pieces
        .iter()
        .filter(|piece| {
            piece.placement.content == TileContent::Summary
                && has_visible_body_row(piece.placement.frame)
        })
        .map(|piece| piece.placement.frame.clip())
        .collect();
    grid.record_painted_body(prepared.drawing, TileGridContents::Shown, frames);
}

pub(super) fn prepare_grid<Id: Clone + Eq + Debug>(
    grid: &mut TileGrid<Id>,
    area: Rect,
    growth: TileGrowth,
    contents: TileGridContents,
    cells: &impl TileCells<Id>,
) -> PreparedGrid<Id> {
    grid.set_draw_layout(area, growth);
    cells.prepare_moving_frame(
        || grid.preparation_allocations(area, growth),
        || grid.motion_preparation_allocations(area, growth),
    );
    let (selected, preparation) =
        grid.sync_measured_demands(growth, cells.column_order(), |widths| {
            let mut demands = cells.demands(widths);
            add_readout_rows(&mut demands, widths);
            demands
        });
    if matches!(preparation, ColumnPreparation::Reassigned) {
        cells.prepare_moving_frame(
            || grid.preparation_allocations(area, growth),
            || grid.motion_preparation_allocations(area, growth),
        );
    }
    let cells_widths = selected.widths;
    let cells_demands = selected.demands;
    let progress = grid.progress();
    grid.measure_row_steps(
        area,
        growth,
        progress,
        |content, area| cells.rows_drawn(content, area),
        |content, area| cells.rows_kept(content, area),
    );
    let drawing = grid.visible_drawing(contents, progress);
    let (widths, demands) = match grid.display() {
        GridDisplay::Cells => (cells_widths, cells_demands),
        GridDisplay::SummaryAlone => {
            let widths = measurement_widths(grid, area, growth, GridDisplay::SummaryAlone);
            let mut demands = cells.demands(&widths);
            add_readout_rows(&mut demands, &widths);
            (widths, demands)
        },
    };
    PreparedGrid {
        drawing,
        widths,
        demands,
    }
}

/// Widths used to measure the display that will be drawn this frame.
pub(super) fn measurement_widths<Id: Clone + Eq + Debug>(
    grid: &TileGrid<Id>,
    area: Rect,
    growth: TileGrowth,
    display: GridDisplay,
) -> Vec<(TileContent<Id>, u16)> {
    match display {
        GridDisplay::Cells => grid.content_widths(area, growth),
        GridDisplay::SummaryAlone => {
            vec![(TileContent::Summary, frame_inner(area).width)]
        },
    }
}

/// Add the readout's row to what every cell asks for.
///
/// Each cell gets it at the width its contents were measured at, and
/// only where that width can display the readout -- the same width
/// [`draw_tile_grid`](crate::draw_tile_grid) goes on to write in the readout.
pub(in crate::tiles) fn add_readout_rows<Id: Clone + Eq>(
    demands: &mut TileDemands<Id>,
    widths: &[(TileContent<Id>, u16)],
) {
    let summary_width = measured_width(widths, &TileContent::Summary);
    demands.summary = demands
        .summary
        .saturating_add(usize::from(rows_readout_height(summary_width)));
    for demand in &mut demands.groups {
        let width = measured_width(widths, &TileContent::Group(demand.id.clone()));
        demand.rows = demand
            .rows
            .saturating_add(usize::from(rows_readout_height(width)));
    }
}

/// The width `content` was measured at: its own entry in `widths`, or
/// the narrowest cell on screen for a group that has no cell yet, which
/// is the width it will have once the grid has opened one for it.
pub(super) fn measured_width<Id: Eq>(
    widths: &[(TileContent<Id>, u16)],
    content: &TileContent<Id>,
) -> u16 {
    widths
        .iter()
        .find(|(measured, _)| measured == content)
        .map_or_else(
            || {
                widths
                    .iter()
                    .map(|&(_, width)| width)
                    .min()
                    .unwrap_or_default()
            },
            |&(_, width)| width,
        )
}

/// Whether a placement has a pane-interior row visible between its
/// clip's frame rows.
pub(in crate::tiles) fn has_visible_body_row(frame: PaneFrame) -> bool {
    let body = frame.inner();
    let clip_body = frame_inner(frame.clip());
    if body.is_empty() || clip_body.is_empty() {
        return false;
    }
    let shares_columns = body.left() < clip_body.right() && clip_body.left() < body.right();
    let shifted_top = i64::from(body.top()) + i64::from(frame.shift());
    let shifted_bottom = i64::from(body.bottom()) + i64::from(frame.shift());
    shares_columns
        && shifted_top < i64::from(clip_body.bottom())
        && shifted_bottom > i64::from(clip_body.top())
}
