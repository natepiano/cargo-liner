//! The sizes and timings a tile grid is laid out and animated with.

use std::num::NonZeroU16;

use super::constants::FOCUS_ANIMATION_MILLIS;
use super::constants::MAX_PENDING_STEPS;
use super::constants::MIN_STEP_MILLIS;
use super::constants::MIN_TILE_HEIGHT;
use super::constants::MIN_TILE_WIDTH;
use super::constants::TILE_ANIMATION_MILLIS;
use super::constants::TILE_BORDER_ROWS;
use super::constants::TILE_DEMAND_STEP;
use crate::TileView;

/// How a summary competes with the tiles for a column's rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SummaryRowAllocation {
    /// All panes share rows and lend unused room.
    #[default]
    Shared,
    /// Reserve the summary's measured rows before serving tile demands.
    BeforeTiles,
}

/// Whether a terminal narrower than the core width can show a single column.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TileWidthFloor {
    /// Every column must meet the configured minimum width.
    #[default]
    Required,
    /// Keep one column and let its content use its below-core presentation.
    CompressSingleColumn,
}

/// The framed rows a cell uses now and the stepped demand that controls
/// layout motion.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct CellRowDemand {
    /// Rows the current content and frame use.
    exact_framed:   u16,
    /// Rows after content demand is rounded to a layout step.
    stepped_framed: u16,
}

impl CellRowDemand {
    /// A test or retained layout demand whose exact and stepped rows agree.
    pub(super) const fn uniform(framed: u16) -> Self {
        Self {
            exact_framed:   framed,
            stepped_framed: framed,
        }
    }

    /// Rows the current content and frame use.
    pub(super) const fn exact_framed(self) -> u16 { self.exact_framed }

    /// Rows that control layout depth and motion.
    pub(super) const fn stepped_framed(self) -> u16 { self.stepped_framed }

    /// Keep this layout step while accepting a new exact demand.
    pub(super) const fn with_exact_from(self, current: Self) -> Self {
        Self {
            exact_framed: current.exact_framed,
            ..self
        }
    }
}

/// The sizes and timings a [`super::TileGrid`] lays its cells out and
/// animates them with. Every grid runs on [`Self::default`], which
/// reads the constants in [`super::constants`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TileSettings {
    /// Which rule selects command cells or the summary alone.
    pub(super) view:                   TileView,
    /// Whether the summary reserves its measured rows before tile sharing.
    pub(super) summary_row_allocation: SummaryRowAllocation,
    /// Rows one cell standing alone needs; see [`MIN_TILE_HEIGHT`].
    pub(super) min_tile_height:        NonZeroU16,
    /// Columns one cell standing alone needs; see [`MIN_TILE_WIDTH`].
    pub(super) min_tile_width:         u16,
    /// Whether one column can use the content's below-core presentation.
    pub(super) tile_width_floor:       TileWidthFloor,
    /// Rows a cell spends on its own border; see [`TILE_BORDER_ROWS`].
    pub(super) border_rows:            u16,
    /// Rows of content one step of demand is worth; see
    /// [`TILE_DEMAND_STEP`].
    pub(super) demand_step:            usize,
    /// How long one change to the grid takes; see
    /// [`TILE_ANIMATION_MILLIS`].
    pub(super) animation_millis:       u64,
    /// Floor on one step of a ripple; see [`MIN_STEP_MILLIS`].
    pub(super) min_step_millis:        u64,
    /// How long the resize a step of the focus ring asks for takes; see
    /// [`FOCUS_ANIMATION_MILLIS`].
    pub(super) focus_animation_millis: u64,
    /// Steps the grid queues before it settles the rest in one move;
    /// see [`MAX_PENDING_STEPS`].
    pub(super) max_pending_steps:      usize,
}

impl Default for TileSettings {
    fn default() -> Self {
        Self {
            view:                   TileView::Cells,
            summary_row_allocation: SummaryRowAllocation::Shared,
            min_tile_height:        NonZeroU16::MIN.saturating_add(MIN_TILE_HEIGHT - 1),
            min_tile_width:         MIN_TILE_WIDTH,
            tile_width_floor:       TileWidthFloor::Required,
            border_rows:            TILE_BORDER_ROWS,
            demand_step:            TILE_DEMAND_STEP,
            animation_millis:       TILE_ANIMATION_MILLIS,
            min_step_millis:        MIN_STEP_MILLIS,
            focus_animation_millis: FOCUS_ANIMATION_MILLIS,
            max_pending_steps:      MAX_PENDING_STEPS,
        }
    }
}

impl TileSettings {
    /// The exact framed rows for `rows` of content and the layout demand after
    /// rounding that content up to a whole [`Self::demand_step`].
    pub(super) fn demanded_rows(&self, rows: usize) -> CellRowDemand {
        let exact = u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_add(self.border_rows);
        let stepped = rows
            .div_ceil(self.demand_step)
            .saturating_mul(self.demand_step);
        let stepped = u16::try_from(stepped)
            .unwrap_or(u16::MAX)
            .saturating_add(self.border_rows);
        CellRowDemand {
            exact_framed:   exact,
            stepped_framed: stepped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demanded_rows(rows: usize) -> u16 {
        TileSettings::default().demanded_rows(rows).stepped_framed()
    }

    /// Demand is quantised, so a cell has to gain a whole
    /// [`TILE_DEMAND_STEP`] before it asks for anything more.
    #[test]
    fn demand_holds_still_until_it_has_a_whole_step_more_to_ask_for() {
        assert_eq!(demanded_rows(1), demanded_rows(TILE_DEMAND_STEP));
        assert!(demanded_rows(TILE_DEMAND_STEP + 1) > demanded_rows(TILE_DEMAND_STEP));
        assert_eq!(
            demanded_rows(0),
            TILE_BORDER_ROWS,
            "an empty cell asks for nothing beyond its border"
        );
    }
}
