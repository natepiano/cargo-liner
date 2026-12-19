#[cfg(test)]
use super::AtomicOrdering;
#[cfg(test)]
use super::AtomicUsize;
use super::BackgroundTransparency;
use super::Buffer;
use super::CandidateDepthSelection;
use super::CandidateMeasurementFreshness;
use super::CellAppearance;
use super::CellHit;
use super::CellIdentity;
use super::CellIndex;
use super::CellRowDemand;
use super::CellTransition;
use super::CellTravel;
use super::CheckedLayoutAdmission;
use super::ColumnLayout;
use super::ColumnPlan;
use super::ColumnPreparation;
use super::ColumnRanks;
use super::CycleDirection;
use super::Debug;
use super::DemandSync;
use super::DestinationDepthStatus;
use super::DestinationHeightBounds;
#[cfg(test)]
use super::DestinationRowUse;
use super::Direction;
use super::Duration;
use super::EndpointLayoutRules;
use super::FilledColumnFit;
use super::Focus;
use super::FocusLocation;
use super::FocusedPaneTint;
use super::FrameCellRowAnswers;
use super::FrameCellRowUsage;
use super::FrameHeightFit;
use super::FrameRowAnswer;
use super::FullScreenPiece;
use super::Grid;
use super::GridDisplay;
use super::GridMotion;
use super::GridVisualState;
use super::HeightSnap;
use super::HeldCellLayout;
use super::Instant;
use super::LastPainted;
use super::LastSettledCellGeometry;
use super::Layout;
use super::LayoutDemandMeasurement;
use super::LayoutSelection;
use super::LayoutSelectionInputs;
use super::MOVING_HEIGHT_PROBE_STEP;
use super::MotionClock;
use super::MotionHeightPath;
use super::MotionSpanBounds;
#[cfg(test)]
use super::MotionTiming;
use super::NonZeroU16;
use super::OnceLock;
use super::Ordering;
use super::PROGRESS_SCALE;
use super::PaneFrame;
use super::PieceHeightPath;
use super::PieceHeightSnap;
use super::PieceName;
use super::Position;
use super::QueuedArrangement;
use super::Rect;
use super::Repaint;
use super::ResolvedPane;
use super::ResolvedPaneLayout;
use super::RetainedRows;
use super::RetargetedHeightConstraints;
use super::RetargetedMotionDestination;
use super::RowDemandChange;
use super::RowUsePurpose;
use super::SelectedLayoutMeasurements;
use super::SelectedLayoutPlan;
use super::Slot;
use super::SummaryRowAllocation;
use super::TABLE_CELL;
use super::TileAction;
use super::TileColumnOrder;
use super::TileContent;
use super::TileDemands;
use super::TileDrawing;
use super::TileGridContents;
use super::TileGrowth;
use super::TileMeasurements;
use super::TilePiece;
use super::TilePlacement;
use super::TileSettings;
use super::TileView;
use super::TileWidthFloor;
use super::Turns;
use super::VecDeque;
use super::candidate_content_widths;
use super::cell_of;
use super::cell_wants;
use super::cells;
use super::claims;
use super::column_bands;
use super::column_layout;
use super::constraints_for_sizes;
use super::content_of;
use super::draw;
use super::eased;
use super::fill_retargeted_columns;
use super::fills;
use super::fits;
use super::frame_height_fit;
use super::frame_inner;
use super::frame_painted_rows;
use super::frame_retained_rows;
use super::host;
use super::kept;
use super::lerp_rect;
use super::measure_cell_retained_rows;
use super::measure_destination_rows;
use super::measure_frame_row_use;
use super::moving_cell;
use super::place_band_pieces;
use super::queued_cells_keep_endpoint_columns;
use super::share_borders;
use super::summary_depth;
use super::summary_reach;
use super::summary_share;
use super::summary_span;
use super::travel_progress;
use super::union;
/// The grid's cells and the transition it is playing, if any.
///
/// Cell one is the summary and is always there; every other cell draws
/// one group, keyed by the app's `Id`, or stands empty. The app feeds
/// the grid what each cell is asking for through [`Self::sync`], draws
/// what [`Self::placements`] hands back, and moves it on with
/// [`Self::tick`] and [`Self::apply`].
pub struct TileGrid<Id> {
    /// Cells after the summary, in cell order. The summary is cell one
    /// and is not held here, so the grid never falls below one cell.
    pub(super) slots:                  Vec<Slot<Id>>,
    /// Summary depth of `slots`.
    pub(super) depth:                  usize,
    /// Arrangements waiting their turn, each one cell's move from the
    /// one before it. Only ever one of them is in flight, which is what
    /// makes a change propagate through the grid instead of happening
    /// to every cell at once.
    pub(super) pending:                VecDeque<Step<Id>>,
    /// What each cell is currently drawn at, which is what a change
    /// animates away from. Empty until the first scan settles it.
    pub(super) held:                   HeldCellLayout,
    /// What every cell is asking for, as the last scan left it.
    pub(super) demands:                TileDemands<Id>,
    /// Whether the geometry is settled or playing a timed move.
    pub(super) motion:                 GridMotion<Id>,
    /// The rect the last frame laid out, so [`Self::add`] can tell
    /// whether the cells it would create still fit on screen.
    pub(super) area:                   Rect,
    /// How the grid grows, as the last frame had it. Retained so a
    /// mouse click can resolve the same geometry the frame drew without
    /// the caller carrying the settings to every hit test.
    pub(super) growth:                 TileGrowth,
    /// The view drawing, hit-testing and focus movement share until a
    /// settled frame commits another one.
    pub(super) held_display:           GridDisplay,
    /// Identity for the next cell opened or emptied.
    pub(super) next_slot:              u64,
    /// The cell the focus ring is on.
    pub(super) focus:                  Focus<Id>,
    /// The sizes and timings the grid is laid out and animated with.
    pub(super) settings:               TileSettings,
    /// The body paint used for both visual comparison and input.
    pub(super) last_painted:           LastPainted<Id>,
    pub(super) motion_clock:           MotionClock,
    /// Content-row usage at every size inspected during the current frame.
    pub(super) frame_row_usage:        Vec<FrameCellRowUsage<Id>>,
    /// Cell geometry drawn by the last settled frame.
    pub(super) last_settled_geometry:  LastSettledCellGeometry,
    /// One-way heights selected by the current motion's earlier frames.
    pub(super) motion_heights:         MotionHeightPath,
    /// Filled destination geometry constrained by a content change in flight.
    pub(super) retargeted_destination: RetargetedMotionDestination,
    /// Admission is checked once until an arrangement or its rules change.
    pub(super) layout_admission:       OnceLock<CheckedLayoutAdmission>,
    /// One owner retains the candidate choice and its reuse inputs.
    pub(super) selected_plan:          SelectedLayoutPlan<Id>,
    /// Detail ranks are independent of width-dependent row demands.
    pub(super) column_ranks:           ColumnRanks<Id>,
    #[cfg(test)]
    pub(super) admission_checks:       AtomicUsize,
}

/// The arrangement a transition is moving away from.
pub(super) struct Transition<Id> {
    /// The cells as they stood before the change.
    pub(super) from:         Vec<Slot<Id>>,
    /// What those cells were drawn at. Snapshotted rather than
    /// recomputed, because by the time a transition starts the demands
    /// it is moving away from have already been replaced by the ones it
    /// is moving toward.
    pub(super) held:         HeldCellLayout,
    /// Exact cell geometry drawn before the motion began.
    pub(super) source:       Box<Grid>,
    /// When the motion began.
    pub(super) started:      Instant,
    /// How long this one step runs for.
    pub(super) millis:       u64,
    /// Whether the destination depth has seen its drawn widths.
    pub(super) depth_status: DestinationDepthStatus,
}

/// One arrangement waiting its turn, and how long the move into it
/// takes once it comes up.
pub(super) struct Step<Id> {
    /// The cells as this step leaves them.
    pub(super) slots:        Vec<Slot<Id>>,
    /// Summary depth at the end of this step.
    pub(super) depth:        usize,
    /// How long the move into `slots` runs for.
    pub(super) millis:       u64,
    /// Whether the destination depth has seen its drawn widths.
    pub(super) depth_status: DestinationDepthStatus,
}

impl<Id: Clone + Eq + Debug> Default for TileGrid<Id> {
    fn default() -> Self { Self::new() }
}

impl<Id: Clone + Eq + Debug> TileGrid<Id> {
    /// A grid holding nothing but the summary.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots:                         Vec::new(),
            depth:                         1,
            pending:                       VecDeque::new(),
            held:                          HeldCellLayout {
                rows:          Vec::new(),
                focused:       FocusLocation::Departing,
                summary_span:  1,
                summary_depth: 1,
            },
            demands:                       TileDemands::default(),
            motion:                        GridMotion::Settled,
            area:                          Rect::ZERO,
            growth:                        TileGrowth::default(),
            held_display:                  GridDisplay::Cells,
            next_slot:                     0,
            focus:                         Focus::Summary,
            settings:                      TileSettings::default(),
            last_painted:                  LastPainted::NeverPainted,
            motion_clock:                  MotionClock::Elapsed,
            frame_row_usage:               Vec::new(),
            last_settled_geometry:         LastSettledCellGeometry::default(),
            motion_heights:                MotionHeightPath::default(),
            retargeted_destination:        RetargetedMotionDestination::default(),
            layout_admission:              OnceLock::new(),
            selected_plan:                 SelectedLayoutPlan::Unmeasured,
            column_ranks:                  ColumnRanks::SourceOrder,
            #[cfg(test)]
            admission_checks:              AtomicUsize::new(0),
        }
    }

    /// Sets the core width, including its frame. The floor is required by default.
    pub fn set_min_tile_width(&mut self, width: u16) {
        let width = width.max(super::constants::MIN_TILE_WIDTH);
        self.update_layout_rules(
            self.area,
            EndpointLayoutRules {
                min_tile_width: width,
                ..EndpointLayoutRules::new(self.growth, &self.settings)
            },
        );
    }

    /// Sets whether a terminal below the core width keeps a compressed column.
    pub fn set_tile_width_floor(&mut self, floor: TileWidthFloor) {
        self.update_layout_rules(
            self.area,
            EndpointLayoutRules {
                width_floor: floor,
                ..EndpointLayoutRules::new(self.growth, &self.settings)
            },
        );
    }

    /// Sets the rule that chooses command cells or the summary alone.
    ///
    /// A motion retains the view it began with. A settled grid applies
    /// a view at once.
    pub const fn set_view(&mut self, view: TileView) {
        self.settings.view = view;
        if !matches!(self.motion, GridMotion::Settled) {
            return;
        }
        match view {
            TileView::Summary => self.held_display = GridDisplay::SummaryAlone,
            TileView::Cells => self.held_display = GridDisplay::Cells,
        }
    }

    /// Sets the shortest height a tile may occupy, including its frame.
    pub fn set_min_tile_height(&mut self, height: u16) {
        let height =
            NonZeroU16::MIN.saturating_add(height.max(super::constants::MIN_TILE_HEIGHT) - 1);
        self.update_layout_rules(
            self.area,
            EndpointLayoutRules {
                min_tile_height: height,
                ..EndpointLayoutRules::new(self.growth, &self.settings)
            },
        );
    }

    /// Choose whether the summary keeps its measured rows before the tiles.
    pub fn set_summary_row_allocation(&mut self, allocation: SummaryRowAllocation) {
        self.update_layout_rules(
            self.area,
            EndpointLayoutRules {
                summary_allocation: allocation,
                ..EndpointLayoutRules::new(self.growth, &self.settings)
            },
        );
    }

    /// Probe destination row steps, then nearby heights this moving frame may use.
    pub(in crate::tiles) fn measure_row_steps(
        &mut self,
        area: Rect,
        growth: TileGrowth,
        progress: u32,
        mut rows_drawn: impl FnMut(&TileContent<Id>, Rect) -> u16,
        mut rows_kept: impl FnMut(&TileContent<Id>, Rect) -> u16,
    ) {
        self.frame_row_usage.clear();
        if !self.holds_in(area, growth) {
            if matches!(self.motion, GridMotion::Settled) {
                self.held_display = GridDisplay::SummaryAlone;
                self.last_settled_geometry = LastSettledCellGeometry::NoCellsFrame;
            }
            return;
        }
        let contents: Vec<TileContent<Id>> = cells(&self.slots)
            .into_iter()
            .map(|(content, _)| content)
            .collect();
        let mut frame_row_usage: Vec<_> = contents
            .iter()
            .cloned()
            .map(|content| FrameCellRowUsage {
                content,
                rows: FrameCellRowAnswers::default(),
            })
            .collect();
        let held = self.drawn_held();
        let cells_grid = Grid::with_row_use(
            area,
            &held,
            growth,
            &self.settings,
            &mut |index, area, purpose| {
                contents.get(index).map_or(area.height, |_| {
                    let kept = measure_cell_retained_rows(
                        &mut frame_row_usage[index],
                        area,
                        &mut rows_drawn,
                        &mut rows_kept,
                    );
                    match purpose {
                        RowUsePurpose::RetainContent => kept,
                        RowUsePurpose::PaintContent => {
                            match frame_row_usage[index].rows.answer(area) {
                                FrameRowAnswer::Measured(rows) => rows.drawn,
                                FrameRowAnswer::Unmeasured => area.height,
                            }
                        },
                    }
                })
            },
        );
        let cells_grid = self.bound_retargeted_destination(
            cells_grid,
            &contents,
            &mut frame_row_usage,
            &mut rows_drawn,
            &mut rows_kept,
        );
        self.frame_row_usage = frame_row_usage;
        self.commit_display();
        if matches!(self.motion, GridMotion::Settled) {
            self.last_settled_geometry = if self.held_display == GridDisplay::Cells {
                LastSettledCellGeometry::Drawn {
                    area,
                    growth,
                    grid: cells_grid,
                }
            } else {
                LastSettledCellGeometry::NoCellsFrame
            };
            self.motion_heights = MotionHeightPath::default();
            return;
        }
        if self.held_display != GridDisplay::Cells || !matches!(self.motion, GridMotion::Moving(_))
        {
            self.motion_heights = MotionHeightPath::default();
            return;
        }
        if progress >= PROGRESS_SCALE {
            self.motion_heights = MotionHeightPath::default();
            return;
        }
        self.measure_moving_height_rows(area, growth, progress, &mut rows_drawn, &mut rows_kept);
    }

    /// Keep a filled content retarget from reversing unchanged resident heights.
    fn bound_retargeted_destination(
        &mut self,
        mut grid: Grid,
        contents: &[TileContent<Id>],
        row_usage: &mut Vec<FrameCellRowUsage<Id>>,
        rows_drawn: &mut impl FnMut(&TileContent<Id>, Rect) -> u16,
        rows_kept: &mut impl FnMut(&TileContent<Id>, Rect) -> u16,
    ) -> Grid {
        if matches!(
            self.retargeted_destination,
            RetargetedMotionDestination::Filled { .. }
        ) {
            let ordinary_panes = grid.resolved.panes.clone();
            if self.apply_retargeted_destination(&mut grid) {
                let measured = measure_destination_rows(
                    &grid.resolved.panes,
                    contents,
                    row_usage,
                    rows_drawn,
                    rows_kept,
                );
                if let RetargetedMotionDestination::Filled { row_use, .. } =
                    &self.retargeted_destination
                    && *row_use == measured
                {
                    return grid;
                }
                grid.resolved = ResolvedPaneLayout::new(ordinary_panes);
            }
            self.retargeted_destination = RetargetedMotionDestination::Unconstrained;
        }
        let GridMotion::Moving(transition) = &self.motion else {
            return grid;
        };
        if self.motion_heights.piece_heights.is_empty() || grid.columns != transition.source.columns
        {
            return grid;
        }
        let wants = cell_wants(&self.demands, &self.slots, &self.settings);
        let changed = contents
            .iter()
            .enumerate()
            .map(|(index, content)| {
                let source_cell = match content {
                    TileContent::Summary => Some(TABLE_CELL),
                    TileContent::Group(id) => cell_of(&transition.from, &Slot::Group(id.clone())),
                    TileContent::Empty(_) => None,
                };
                source_cell
                    .and_then(|cell| transition.held.rows.get(cell.saturating_sub(TABLE_CELL)))
                    .is_some_and(|source| source.exact_framed() != wants[index].exact_framed())
            })
            .collect::<Vec<_>>();
        if !changed.iter().any(|&changed| changed) {
            return grid;
        }
        let mut panes = grid.resolved.panes.clone();
        let DestinationHeightBounds::Constrained(bounds) =
            self.bound_resident_heights(&grid, contents, &changed, row_usage, &mut panes)
        else {
            return grid;
        };
        let constraints = RetargetedHeightConstraints {
            contents,
            row_demands: &wants,
            changed_demands: &changed,
            bounds: &bounds,
        };
        if fill_retargeted_columns(
            &grid,
            &mut panes,
            &constraints,
            row_usage,
            rows_drawn,
            rows_kept,
        ) == FilledColumnFit::NoFit
        {
            return grid;
        }
        grid.resolved = ResolvedPaneLayout::new(panes.clone());
        let row_use = measure_destination_rows(&panes, contents, row_usage, rows_drawn, rows_kept);
        self.retargeted_destination = RetargetedMotionDestination::Filled {
            area: grid.area,
            growth: self.growth,
            rows: wants,
            columns: grid.columns.clone(),
            span: grid.span,
            panes,
            row_use,
        };
        grid
    }

    /// Restrict resident heights to their drawn direction and empty height floor.
    fn bound_resident_heights(
        &self,
        grid: &Grid,
        contents: &[TileContent<Id>],
        changed: &[bool],
        row_usage: &[FrameCellRowUsage<Id>],
        panes: &mut [ResolvedPane<usize>],
    ) -> DestinationHeightBounds {
        let GridMotion::Moving(transition) = &self.motion else {
            return DestinationHeightBounds::Ordinary;
        };
        let drawing = self.drawing_at_with_height_snap(
            grid.area,
            self.growth,
            self.motion_heights.progress,
            &HeightSnap::Off,
        );
        let mut bounds = vec![
            MotionSpanBounds {
                smallest: grid.rules.min_tile_height.get().saturating_sub(1),
                largest:  grid.area.height.saturating_sub(1),
            };
            panes.len()
        ];
        let mut constrained = false;
        for (index, pane) in panes.iter_mut().enumerate() {
            let Some(content) = contents.get(pane.pane.saturating_sub(TABLE_CELL)) else {
                continue;
            };
            let empty = match content {
                TileContent::Summary => false,
                TileContent::Group(id) => {
                    !self.demands.holds(id)
                        && row_usage.iter().any(|cell| {
                            &cell.content == content
                                && cell.rows.values().any(|rows| {
                                    rows.height > 0 && rows.fit == FrameHeightFit::Whole
                                })
                                && cell.rows.values().all(|rows| rows.drawn == 0)
                        })
                },
                TileContent::Empty(_) => true,
            };
            if changed[pane.pane.saturating_sub(TABLE_CELL)] && !empty {
                continue;
            }
            let source_cell = match content {
                TileContent::Summary => Some(TABLE_CELL),
                TileContent::Group(id) => cell_of(&transition.from, &Slot::Group(id.clone())),
                TileContent::Empty(cell) => cell
                    .checked_sub(TABLE_CELL + 1)
                    .and_then(|index| self.slots.get(index))
                    .and_then(|slot| cell_of(&transition.from, slot)),
            };
            let Some(source) = source_cell.and_then(|cell| transition.source.cell(cell)) else {
                continue;
            };
            let Some(previous) = drawing
                .pieces
                .iter()
                .position(|piece| &piece.placement.content == content)
                .and_then(|piece| self.motion_heights.piece_heights.get(piece))
                .copied()
            else {
                continue;
            };
            let previous_span = previous
                .saturating_sub(1)
                .max(bounds[index].smallest)
                .min(bounds[index].largest);
            if empty {
                bounds[index].largest = previous_span;
            } else {
                match previous.cmp(&source.height) {
                    Ordering::Less => bounds[index].largest = previous_span,
                    Ordering::Greater => bounds[index].smallest = previous_span,
                    Ordering::Equal => {},
                }
            }
            let span = pane.area.height.saturating_sub(1);
            let retained = span.clamp(bounds[index].smallest, bounds[index].largest);
            constrained |= retained != span;
            pane.area.height = retained.saturating_add(1);
        }
        if constrained {
            DestinationHeightBounds::Constrained(bounds)
        } else {
            DestinationHeightBounds::Ordinary
        }
    }

    /// Apply a filled endpoint only while its layout inputs still agree.
    fn apply_retargeted_destination(&self, grid: &mut Grid) -> bool {
        let RetargetedMotionDestination::Filled {
            area,
            growth,
            rows,
            columns,
            span,
            panes,
            ..
        } = &self.retargeted_destination
        else {
            return false;
        };
        if *area != grid.area
            || *growth != self.growth
            || *rows != cell_wants(&self.demands, &self.slots, &self.settings)
            || *columns != grid.columns
            || *span != grid.span
            || panes
                .iter()
                .any(|pane| pane.area.height < grid.rules.min_tile_height.get())
        {
            return false;
        }
        grid.resolved = ResolvedPaneLayout::new(panes.clone());
        true
    }

    /// Probe the one-way candidates used to place this moving frame.
    fn measure_moving_height_rows(
        &mut self,
        area: Rect,
        growth: TileGrowth,
        progress: u32,
        rows_drawn: &mut impl FnMut(&TileContent<Id>, Rect) -> u16,
        rows_kept: &mut impl FnMut(&TileContent<Id>, Rect) -> u16,
    ) {
        let drawing = self.drawing_at_with_height_snap(area, growth, progress, &HeightSnap::Off);
        if self.motion_heights.area != area
            || self.motion_heights.growth != growth
            || progress < self.motion_heights.progress
            || self.motion_heights.piece_heights.len() != drawing.pieces.len()
        {
            self.motion_heights = MotionHeightPath::default();
        }
        let probes = drawing
            .pieces
            .into_iter()
            .enumerate()
            .filter_map(|(index, piece)| match piece.height_snap {
                PieceHeightSnap::Search { start, end } => Some((
                    index,
                    piece.placement.content,
                    piece.placement.frame.clip(),
                    start,
                    end,
                )),
                PieceHeightSnap::Settled | PieceHeightSnap::KeepStartingHeight => None,
            })
            .collect::<Vec<_>>();
        let mut frame_row_usage = std::mem::take(&mut self.frame_row_usage);
        for (index, content, rect, start, end) in probes {
            let previous = self
                .motion_heights
                .piece_heights
                .get(index)
                .copied()
                .unwrap_or(start);
            let mut lower = previous.min(end);
            let upper = previous.max(end);
            let interpolated = rect.height.clamp(lower, upper);
            let previous_area = draw::content_area(frame_inner(Rect {
                height: previous,
                ..rect
            }));
            measure_frame_row_use(
                &mut frame_row_usage,
                &content,
                previous_area,
                rows_drawn,
                rows_kept,
            );
            if frame_height_fit(&frame_row_usage, &content, previous_area)
                == FrameHeightFit::LeavesGap
            {
                let filled = frame_painted_rows(&frame_row_usage, &content, previous_area)
                    .saturating_add(previous.saturating_sub(previous_area.height));
                lower = lower.min(filled);
            }
            let probe_from = if frame_height_fit(&frame_row_usage, &content, previous_area)
                == FrameHeightFit::Whole
            {
                previous
            } else {
                interpolated
            };
            let toward_end = match probe_from.cmp(&end) {
                Ordering::Less => probe_from.saturating_add(MOVING_HEIGHT_PROBE_STEP),
                Ordering::Equal => probe_from,
                Ordering::Greater => probe_from.saturating_sub(MOVING_HEIGHT_PROBE_STEP),
            }
            .clamp(lower, upper);
            for height in [interpolated, previous, toward_end, end] {
                let area = draw::content_area(frame_inner(Rect { height, ..rect }));
                let drawn = measure_frame_row_use(
                    &mut frame_row_usage,
                    &content,
                    area,
                    rows_drawn,
                    rows_kept,
                );
                if frame_height_fit(&frame_row_usage, &content, area) == FrameHeightFit::Filled {
                    continue;
                }
                let frame_rows = height.saturating_sub(area.height);
                let filled_height = drawn.saturating_add(frame_rows).clamp(lower, upper);
                let filled_area = draw::content_area(frame_inner(Rect {
                    height: filled_height,
                    ..rect
                }));
                measure_frame_row_use(
                    &mut frame_row_usage,
                    &content,
                    filled_area,
                    rows_drawn,
                    rows_kept,
                );
            }
        }
        self.frame_row_usage = frame_row_usage;
        self.select_moving_heights(area, growth, progress);
    }

    /// Select and retain heights for this measured motion frame.
    fn select_moving_heights(&mut self, area: Rect, growth: TileGrowth, progress: u32) {
        let previous_heights = self.motion_heights.piece_heights.clone();
        let height_snap = HeightSnap::Frame {
            row_usage: &self.frame_row_usage,
            path:      PieceHeightPath::AdvanceFrom(&previous_heights),
        };
        let drawing = self.drawing_at_with_height_snap(area, growth, progress, &height_snap);
        self.motion_heights = MotionHeightPath {
            area,
            growth,
            progress,
            piece_heights: drawing
                .pieces
                .iter()
                .map(|piece| piece.placement.frame.clip().height)
                .collect(),
        };
    }

    /// Commit the view for a settled frame whose cells fit the area.
    ///
    /// Only the area decides: rows a cell cannot show go to its hidden
    /// count rather than switching the view.
    const fn commit_display(&mut self) {
        if !matches!(self.motion, GridMotion::Settled) {
            return;
        }
        self.held_display = match self.settings.view {
            TileView::Summary => GridDisplay::SummaryAlone,
            TileView::Cells => GridDisplay::Cells,
        };
    }

    /// The stored retained-row answer, or every row when unmeasured.
    fn frame_rows_kept(&self, content: &TileContent<Id>, area: Rect) -> u16 {
        match frame_retained_rows(&self.frame_row_usage, content, area) {
            RetainedRows::Unmeasured => area.height,
            RetainedRows::Measured(kept) => kept,
        }
    }

    /// Resolve the destination with the step probes gathered for it.
    pub(super) fn resolved_grid(
        &self,
        area: Rect,
        held: &HeldCellLayout,
        growth: TileGrowth,
    ) -> Grid {
        self.resolved_grid_for(area, &self.slots, held, growth)
    }

    /// Resolve one endpoint arrangement with this pass's retained rows.
    fn resolved_grid_for(
        &self,
        area: Rect,
        slots: &[Slot<Id>],
        held: &HeldCellLayout,
        growth: TileGrowth,
    ) -> Grid {
        let contents: Vec<TileContent<Id>> = cells(slots)
            .into_iter()
            .map(|(content, _)| content)
            .collect();
        let mut grid = Grid::with_row_use(
            area,
            held,
            growth,
            &self.settings,
            &mut |index, area, purpose| {
                contents
                    .get(index)
                    .map_or(area.height, |content| match purpose {
                        RowUsePurpose::RetainContent => self.frame_rows_kept(content, area),
                        RowUsePurpose::PaintContent => {
                            frame_painted_rows(&self.frame_row_usage, content, area)
                        },
                    })
            },
        );
        if slots == self.slots && self.apply_retargeted_destination(&mut grid) {
            return grid;
        }
        grid
    }

    /// What the grid is drawn at, worked out fresh whenever no settled
    /// frame has left an answer behind -- a grid that has never been
    /// synced, or one whose cell count has just changed under the
    /// snapshot.
    pub(super) fn drawn_held(&self) -> HeldCellLayout {
        if self.held.rows.len() == self.count() {
            return self.held.clone();
        }
        HeldCellLayout {
            rows:          cell_wants(&self.demands, &self.slots, &self.settings),
            focused:       self.focused_cell(),
            summary_span:  self.wanted_span(),
            summary_depth: self.depth,
        }
    }

    /// What the grid would be drawn at once this scan is folded in.
    ///
    /// The cells keep the rows they hold while every one of them is
    /// asking for no more than it already has. A single cell asking for
    /// more is the encroachment the whole grid is re-divided on, so
    /// every cell drops back to what it is showing at once rather than
    /// the short one taking its room from whichever neighbour happens
    /// to be next to it.
    fn settled_held(&self) -> HeldCellLayout {
        let wants = cell_wants(&self.demands, &self.slots, &self.settings);
        let focused = self.focused_cell();
        let summary_span = self.wanted_span();
        if wants.len() != self.held.rows.len()
            || self.depth != self.held.summary_depth
            || wants
                .iter()
                .zip(&self.held.rows)
                .any(|(want, held)| want.stepped_framed() > held.stepped_framed())
        {
            return HeldCellLayout {
                rows: wants,
                focused,
                summary_span,
                summary_depth: self.depth,
            };
        }
        let rows = self
            .held
            .rows
            .iter()
            .zip(wants)
            .map(|(&held, current)| held.with_exact_from(current))
            .collect();
        HeldCellLayout {
            rows,
            focused,
            summary_span,
            summary_depth: self.depth,
        }
    }

    /// Columns the summary asks to reach across at the current cell
    /// count, as the last frame's rect and settings have it.
    pub(super) fn wanted_span(&self) -> usize {
        if !self.growth.widen_summary {
            return 1;
        }
        match column_layout(
            self.count(),
            self.depth,
            self.growth,
            self.area,
            &self.settings,
        ) {
            ColumnPlan::Columns(layout) => summary_span(
                self.area,
                layout.columns.widths.len(),
                self.demands.summary_width,
            ),
            ColumnPlan::InsufficientWidth | ColumnPlan::InsufficientRows => 1,
        }
    }

    /// Cells the grid holds, the summary included.
    pub(super) const fn count(&self) -> usize { self.slots.len() + TABLE_CELL }

    /// The interior width of the cell drawing each thing on screen.
    ///
    /// The cell count and resolved summary depth settle the columns
    /// before any column is divided vertically. That lets the app
    /// measure a cell's contents at the width they will be wrapped to
    /// and hand the result back as the demand this same grid divides by.
    pub(in crate::tiles) fn content_widths(
        &self,
        area: Rect,
        growth: TileGrowth,
    ) -> Vec<(TileContent<Id>, u16)> {
        let held = self.demand_measurement_held();
        let ColumnPlan::Columns(layout) = column_layout(
            self.count(),
            held.summary_depth,
            growth,
            area,
            &self.settings,
        ) else {
            return vec![(TileContent::Summary, frame_inner(area).width)];
        };
        let ColumnPlan::Columns(layout) = layout.for_summary(area, &held, &self.settings) else {
            return vec![(TileContent::Summary, frame_inner(area).width)];
        };
        let ColumnLayout {
            widths: column_heights,
            summary_depth: depth,
            ..
        } = layout.columns;
        let opened: Vec<Rect> =
            Layout::horizontal(constraints_for_sizes(&fills(column_heights.len())))
                .split(area)
                .to_vec();
        let mut widths = Vec::with_capacity(self.count());
        for (column, &cells_here) in column_heights.iter().enumerate() {
            let inner = opened
                .get(column)
                .map_or(0, |&rect| frame_inner(share_borders(rect, area)).width);
            widths.extend(std::iter::repeat_n(inner, cells_here));
        }
        if depth > 1 {
            widths.drain(1..depth);
        }
        // The summary alone can reach past its own column, which only
        // the laid-out grid knows.
        let summary = self
            .resolved_grid(area, &held, growth)
            .cell(TABLE_CELL)
            .map(|rect| frame_inner(rect).width);
        cells(&self.slots)
            .into_iter()
            .zip(widths)
            .map(|((content, _), width)| {
                let width = match content {
                    TileContent::Summary => summary.unwrap_or(width),
                    TileContent::Group(_) | TileContent::Empty(_) => width,
                };
                (content, width)
            })
            .collect()
    }

    /// Existing allocation layout used to prepare widths before the demand pass.
    pub(in crate::tiles) fn preparation_allocations(
        &self,
        area: Rect,
        growth: TileGrowth,
    ) -> Vec<(TileContent<Id>, Rect)> {
        if self.display() == GridDisplay::SummaryAlone {
            return vec![(TileContent::Summary, draw::content_area(frame_inner(area)))];
        }
        let layout = self.resolved_grid(area, &self.demand_measurement_held(), growth);
        cells(&self.slots)
            .into_iter()
            .filter_map(|(content, index)| {
                layout
                    .cell(index)
                    .map(|rect| (content, draw::content_area(frame_inner(rect))))
            })
            .collect()
    }

    /// Destination allocations with enough rows for either endpoint of a move.
    /// Source geometry is retained for the whole transition, so intermediate
    /// heights cannot change a provider's measured visible slice.
    pub(in crate::tiles) fn motion_preparation_allocations(
        &self,
        area: Rect,
        growth: TileGrowth,
    ) -> Vec<(TileContent<Id>, Rect)> {
        let mut allocations = self.preparation_allocations(area, growth);
        if let GridMotion::Moving(transition) = &self.motion {
            let source_cells = cells(&transition.from);
            for (content, allocation) in &mut allocations {
                if let Some((_, index)) = source_cells.iter().find(|(source, _)| source == content)
                    && let Some(source) = transition.source.cell(*index)
                {
                    let source = draw::content_area(frame_inner(source));
                    allocation.height = allocation.height.max(source.height);
                }
            }
        }
        allocations
    }

    /// Destination state used to ask cells for their wrapped row demands.
    fn demand_measurement_held(&self) -> HeldCellLayout {
        let mut held = self.drawn_held();
        if matches!(
            self.motion,
            GridMotion::Moving(Transition {
                depth_status: DestinationDepthStatus::AwaitingMeasuredWidths,
                ..
            })
        ) {
            held.summary_depth = 1;
        }
        held
    }

    /// Record the geometry the pane just laid out.
    pub fn set_layout(&mut self, area: Rect, growth: TileGrowth) {
        self.update_layout_rules(area, EndpointLayoutRules::new(growth, &self.settings));
    }

    /// The only rule-writing boundary also retires geometry made under the old rules.
    fn update_layout_rules(&mut self, area: Rect, rules: EndpointLayoutRules) {
        if self.area != area || EndpointLayoutRules::new(self.growth, &self.settings) != rules {
            self.area = area;
            self.growth = rules.growth;
            self.settings.min_tile_width = rules.min_tile_width;
            self.settings.min_tile_height = rules.min_tile_height;
            self.settings.tile_width_floor = rules.width_floor;
            self.settings.summary_row_allocation = rules.summary_allocation;
            self.replan_layout_endpoints();
        }
    }

    /// A changed allocation cannot inherit geometry measured under the old floors.
    /// Keep the requested final cell order, then resolve it through the checked planner.
    fn replan_layout_endpoints(&mut self) {
        self.layout_admission.take();
        let depth = self.target_depth();
        self.complete_arrangement(self.target(), depth);
        self.pending.clear();
        self.motion = GridMotion::Settled;
        self.last_settled_geometry = LastSettledCellGeometry::NoCellsFrame;
        self.frame_row_usage.clear();
        self.motion_heights = MotionHeightPath::default();
        self.retargeted_destination = RetargetedMotionDestination::Unconstrained;
        let rows = cell_wants(&self.demands, &self.slots, &self.settings);
        self.depth = depth;
        self.held = HeldCellLayout {
            rows,
            focused: self.focused_cell(),
            summary_span: self.wanted_span(),
            summary_depth: self.depth,
        };
        self.commit_display();
    }

    /// Record one drawn layout, completing a move that began in another area.
    pub(in crate::tiles) fn set_draw_layout(&mut self, area: Rect, growth: TileGrowth) {
        let area_changed = self.area != area;
        self.set_layout(area, growth);
        if area_changed {
            self.retargeted_destination = RetargetedMotionDestination::Unconstrained;
        }
        if area_changed && matches!(self.motion, GridMotion::Moving(_)) {
            self.advance();
        }
    }

    /// Take the grid to its next step once the one in flight has run
    /// its course, reporting whether it still wants repainting.
    ///
    /// One step at a time, always. A scan that closes two cells and
    /// opens a third is three steps, and they play in order rather than
    /// at once -- three separate travels are followable where three
    /// overlaid on each other are not.
    pub fn tick(&mut self) -> bool {
        if !matches!(self.motion, GridMotion::Settled) && self.progress() >= PROGRESS_SCALE {
            self.advance();
        }
        self.visual_repaint() == Repaint::Needed
    }

    /// Supply the display time for grid motion.
    /// Supply the same time on paused frames to hold the current progress.
    pub const fn sample_motion(&mut self, time: Instant) {
        if !matches!(self.motion_clock, MotionClock::HeldAtHalf) {
            self.motion_clock = MotionClock::Sampled(time);
        }
    }

    /// Whether the next body differs from the last paint. Polling does not consume it.
    #[must_use]
    pub fn visual_repaint(&self) -> crate::Repaint { self.visual_repaint_at(self.progress()) }

    pub(super) fn visual_repaint_at(&self, progress: u32) -> crate::Repaint {
        let LastPainted::Painted { visual, .. } = &self.last_painted else {
            return if matches!(self.motion, GridMotion::Settled) {
                Repaint::NotNeeded
            } else {
                Repaint::Needed
            };
        };
        let drawing = self.visible_drawing(visual.contents, progress);
        // Height-search hints affect measurement, not pixels. The selected frames carry
        // the visible heights; title ownership and column bands also affect pixels.
        let same_pieces = drawing.pieces.len() == visual.drawing.pieces.len()
            && drawing
                .pieces
                .iter()
                .zip(&visual.drawing.pieces)
                .all(|(current, painted)| {
                    current.identity == painted.identity
                        && current.placement == painted.placement
                        && current.name == painted.name
                });
        if same_pieces
            && drawing.column_bands == visual.drawing.column_bands
            && visual.theme == crate::theme()
            && visual.transparent == BackgroundTransparency::current()
            && visual.tint == FocusedPaneTint::current()
        {
            Repaint::NotNeeded
        } else {
            Repaint::Needed
        }
    }

    pub(in crate::tiles) fn visible_drawing(
        &self,
        contents: crate::TileGridContents,
        progress: u32,
    ) -> TileDrawing<Id> {
        if self.display() == GridDisplay::SummaryAlone
            && (contents == TileGridContents::Hidden || crate::frame_inner(self.area).is_empty())
        {
            TileDrawing {
                pieces:       Vec::new(),
                column_bands: Vec::new(),
            }
        } else {
            self.drawing_at(self.area, self.growth, progress)
        }
    }

    /// Give every running command a cell and take back the cells whose
    /// command has gone.
    ///
    /// A command arriving takes the first cell `+` opened and nothing has
    /// claimed, so a developer who made room in advance sees the build
    /// land in it. With no empty cell waiting it opens one of its own. A
    /// command leaving closes its cell wherever that sat, and the grid
    /// comes together over it.
    ///
    /// The cells read in the order `ids` gives, which is the order every
    /// table on the screen reads in: oldest work first. That order is not
    /// fixed once a cell is open -- a driver's cell sorts by the earliest
    /// work still under it, so the last of a queue finishing carries the
    /// cell past whatever started in between. Reaching the new order by
    /// moving cells drew the two of them travelling through each other,
    /// which is the one motion the grid never makes. So a cell the order
    /// has overtaken closes instead, and comes back in behind the cell
    /// that passed it; every cell after it does the same, which is what
    /// carries the change down the rest of the grid a cell at a time.
    ///
    /// The comparison is against where the grid is *headed* rather than
    /// where it stands, so a scan arriving mid-travel adds to the queue
    /// instead of starting the same change over.
    ///
    /// A scan that moves no cell can still re-divide a column: what the
    /// cells are asking for is part of the arrangement, so a command
    /// that has taken on enough new invocations to want another unit of
    /// its column travels there the same way a cell opening does.
    pub fn sync(&mut self, demands: &TileDemands<Id>, growth: TileGrowth) {
        self.sync_demands(demands, growth, DemandSync::Independent);
    }

    /// Fold fixed render demands into the destination in internal tests.
    #[cfg(test)]
    pub(in crate::tiles) fn sync_rendered_demands(
        &mut self,
        demands: &TileDemands<Id>,
        growth: TileGrowth,
    ) {
        self.sync_demands(demands, growth, DemandSync::CurrentRender);
    }

    /// Reconcile fixed demands from a scan or an internal test.
    fn sync_demands(&mut self, demands: &TileDemands<Id>, growth: TileGrowth, sync: DemandSync) {
        self.sync_selected_demands(demands, growth, sync, Self::fixed_selection);
    }

    /// Measure current widths before searching changed layout inputs.
    pub(in crate::tiles) fn sync_measured_demands(
        &mut self,
        growth: TileGrowth,
        order: TileColumnOrder<Id>,
        mut measure: impl FnMut(&[(TileContent<Id>, u16)]) -> TileDemands<Id>,
    ) -> (SelectedLayoutMeasurements<Id>, ColumnPreparation) {
        let previous_slots = self.slots.clone();
        let previous_depth = self.depth;
        let ranks = self.column_ranks.refresh(order);
        if self.column_ranks != ranks {
            self.column_ranks = ranks;
            self.selected_plan = SelectedLayoutPlan::Unmeasured;
        }
        let widths = self.content_widths(self.area, growth);
        let initial = measure(&widths);
        let mut plan = std::mem::replace(&mut self.selected_plan, SelectedLayoutPlan::Unmeasured);
        let selected = self.sync_selected_demands(
            &initial,
            growth,
            DemandSync::CurrentRender,
            |grid, target| {
                let mut inputs = grid.selection_inputs(target, &widths, &initial);
                let mut freshness = CandidateMeasurementFreshness::CurrentWidth;
                if let SelectedLayoutPlan::Selected(previous) = &mut plan {
                    freshness = inputs.refresh_measurements(&previous.inputs, &mut measure);
                    if previous.inputs == inputs {
                        previous.inputs = inputs;
                        return previous.selected.clone();
                    }
                }
                if matches!(freshness, CandidateMeasurementFreshness::CurrentWidth) {
                    inputs.measurements = vec![LayoutDemandMeasurement {
                        widths:  widths.clone(),
                        demands: initial.clone(),
                    }];
                }
                let mut selected =
                    grid.search_destination(target, initial.summary_width, &mut |candidate| {
                        if let Some(measured) = inputs
                            .measurements
                            .iter()
                            .find(|measured| measured.widths == candidate)
                        {
                            return measured.demands.clone();
                        }
                        let demands = measure(candidate);
                        inputs.measurements.push(LayoutDemandMeasurement {
                            widths:  candidate.to_vec(),
                            demands: demands.clone(),
                        });
                        demands
                    });
                if selected.widths.is_empty() {
                    selected.widths.clone_from(&widths);
                }
                inputs.target.clone_from(&selected.slots);
                plan = SelectedLayoutPlan::Selected(Box::new(LayoutSelection {
                    inputs,
                    selected: selected.clone(),
                }));
                selected
            },
        );
        self.selected_plan = plan;
        let preparation = if !self.column_ranks.keeps_source_order()
            && (self.slots != previous_slots || self.depth != previous_depth)
        {
            ColumnPreparation::Reassigned
        } else {
            ColumnPreparation::Prepared
        };
        (selected, preparation)
    }

    /// Read external inputs after the grid reconciles target slots.
    fn selection_inputs(
        &self,
        target: &[Slot<Id>],
        widths: &[(TileContent<Id>, u16)],
        demands: &TileDemands<Id>,
    ) -> LayoutSelectionInputs<Id> {
        LayoutSelectionInputs {
            area:         self.area,
            target:       target.to_vec(),
            growth:       self.growth,
            rules:        EndpointLayoutRules::new(self.growth, &self.settings),
            measurements: vec![LayoutDemandMeasurement {
                widths:  widths.to_vec(),
                demands: demands.clone(),
            }],
        }
    }

    /// Select depth from fixed demands when no provider can measure other widths.
    fn fixed_selection(&self, target: &[Slot<Id>]) -> SelectedLayoutMeasurements<Id> {
        SelectedLayoutMeasurements {
            widths:  Vec::new(),
            demands: self.demands.clone(),
            slots:   target.to_vec(),
            depth:   summary_depth(
                self.area,
                &cell_wants(&self.demands, target, &self.settings),
                self.growth,
                &self.settings,
            ),
        }
    }

    /// Select the first depth that holds the summary at its own measured widths.
    fn search_destination(
        &self,
        target: &[Slot<Id>],
        preferred_width: u16,
        measure: &mut impl FnMut(&[(TileContent<Id>, u16)]) -> TileDemands<Id>,
    ) -> SelectedLayoutMeasurements<Id> {
        let mut selected = self.fixed_selection(target);
        for depth in 1..=usize::from(self.area.height).max(1) {
            let ColumnPlan::Columns(base) = column_layout(
                target.len() + TABLE_CELL,
                depth,
                self.growth,
                self.area,
                &self.settings,
            ) else {
                break;
            };
            if base.columns.summary_depth != depth {
                break;
            }
            if let CandidateDepthSelection::Selected(candidate) =
                self.select_depth(target, &base.columns, preferred_width, measure)
            {
                let stepped: Vec<_> =
                    cell_wants(&candidate.demands, &candidate.slots, &self.settings)
                        .into_iter()
                        .map(|want| CellRowDemand::uniform(want.stepped_framed()))
                        .collect();
                let asked = stepped.first().map_or(0, |want| want.stepped_framed());
                let capacity = summary_share(
                    &stepped,
                    self.area.height,
                    depth,
                    self.growth,
                    self.settings.min_tile_height.get(),
                    self.area,
                    &self.settings,
                );
                selected = candidate;
                if capacity >= asked {
                    break;
                }
            }
        }
        selected
    }

    /// Test each permitted column count and summary span at their own widths.
    fn select_depth(
        &self,
        target: &[Slot<Id>],
        base: &ColumnLayout,
        preferred_width: u16,
        measure: &mut impl FnMut(&[(TileContent<Id>, u16)]) -> TileDemands<Id>,
    ) -> CandidateDepthSelection<Id> {
        for columns in (1..=base.widths.len()).rev() {
            let spans = if self.growth.widen_summary {
                columns
            } else {
                1
            };
            for span in 1..=spans {
                let slots = self.ranked_candidate(target, base, columns);
                let widths = candidate_content_widths(&slots, self.area, base, columns, span);
                let mut demands = measure(&widths);
                demands.summary_width = preferred_width;
                let held = self.candidate_held(&slots, base, &demands);
                let layout = Grid::with_row_use(
                    self.area,
                    &held,
                    self.growth,
                    &self.settings,
                    &mut |_, area, _| area.height,
                );
                let destination: Vec<_> = cells(&slots)
                    .into_iter()
                    .filter_map(|(content, index)| {
                        layout
                            .cell(index)
                            .map(|rect| (content, frame_inner(rect).width))
                    })
                    .collect();
                if widths == destination {
                    return CandidateDepthSelection::Selected(SelectedLayoutMeasurements {
                        widths,
                        demands,
                        depth: base.summary_depth,
                        slots,
                    });
                }
            }
        }
        CandidateDepthSelection::NoFit
    }

    /// Judge a candidate without retained rows or previous frame measurements.
    fn candidate_held(
        &self,
        target: &[Slot<Id>],
        base: &ColumnLayout,
        demands: &TileDemands<Id>,
    ) -> HeldCellLayout {
        HeldCellLayout {
            rows:          cell_wants(demands, target, &self.settings),
            focused:       FocusLocation::Departing,
            summary_span:  if self.growth.widen_summary {
                summary_span(self.area, base.widths.len(), demands.summary_width)
            } else {
                1
            },
            summary_depth: base.summary_depth,
        }
    }

    /// Replace demands and retire admission checks that used the old demands.
    fn replace_demands(&mut self, demands: &TileDemands<Id>) {
        if self.demands != *demands {
            self.layout_admission.take();
            self.demands = demands.clone();
        }
    }

    /// Reconcile one demand observation with the headed arrangement.
    fn sync_selected_demands(
        &mut self,
        demands: &TileDemands<Id>,
        growth: TileGrowth,
        demand_sync: DemandSync,
        select: impl FnOnce(&Self, &[Slot<Id>]) -> SelectedLayoutMeasurements<Id>,
    ) -> SelectedLayoutMeasurements<Id> {
        let row_change = RowDemandChange::between(&self.demands, demands);
        self.replace_demands(demands);
        self.set_layout(self.area, growth);
        if demand_sync == DemandSync::CurrentRender {
            self.fold_rendered_claims();
        }
        let mut arrangement = self.target();
        let mut steps: Vec<Vec<Slot<Id>>> = Vec::new();
        let live = demands.ids();
        Self::remove_departed(&mut arrangement, &live, &mut steps);
        // Worked out against the cells the departed have already given
        // back, so a command arriving in the same scan another leaves
        // takes the room that leaving freed.
        let ids = self.admitted(&arrangement, live, growth);
        // Every cell from the first one out of order onward goes, and
        // the cells before it are the run the grid gets to keep.
        let standing = if self.column_ranks.keeps_source_order() {
            kept(&arrangement, &ids)
        } else {
            ids.len()
        };
        let mut reopening: Vec<Id> = Vec::new();
        while let Some((index, id)) =
            arrangement
                .iter()
                .enumerate()
                .find_map(|(index, slot)| match slot {
                    Slot::Group(id) if !ids.iter().take(standing).any(|held| held == id) => {
                        Some((index, id.clone()))
                    },
                    _ => None,
                })
        {
            reopening.push(id);
            Self::close(&mut arrangement, index, &mut steps);
        }
        for id in ids {
            if arrangement
                .iter()
                .any(|slot| matches!(slot, Slot::Group(held) if held == &id))
            {
                continue;
            }
            // Behind every cell already carrying a command, because the
            // ones still standing are exactly the commands that sort
            // ahead of this one. An empty cell keeps its place: it is a
            // place the reader made, and only a command genuinely
            // arriving claims one -- a cell that closed to let the order
            // through brings its own back rather than eating it.
            let behind = arrangement
                .iter()
                .rposition(|slot| matches!(*slot, Slot::Group(_)))
                .map_or(0, |index| index.saturating_add(1));
            let claimed = if reopening.contains(&id) {
                None
            } else {
                arrangement
                    .iter()
                    .skip(behind)
                    .position(|slot| matches!(*slot, Slot::Empty(_)))
                    .map(|offset| behind.saturating_add(offset))
            };
            match claimed {
                Some(index) => {
                    let empty = arrangement[index].clone();
                    arrangement[index] = Slot::Group(id.clone());
                    if demand_sync != DemandSync::CurrentRender
                        || !self.claim_moving_empty(&empty, &id)
                    {
                        steps.push(arrangement.clone());
                    }
                },
                // Refusing beats a cell too small to read: the command
                // is still in the summary, which is never crowded out.
                None if self.fits(arrangement.len() + TABLE_CELL + 1, growth) => {
                    arrangement.insert(behind, Slot::Group(id));
                    steps.push(arrangement.clone());
                },
                None => (),
            }
        }
        // Nothing moved, but the cells standing still may have changed
        // what they are asking for. Re-dividing the column is a step
        // like any other, and queued as one so it travels rather than
        // snapping.
        let selected = select(self, &arrangement);
        if selected.slots != arrangement {
            steps.push(selected.slots.clone());
        }
        let wanted_depth = selected.depth;
        self.replace_demands(&selected.demands);
        if steps.is_empty() && matches!(self.motion, GridMotion::Moving(_)) {
            if demand_sync == DemandSync::CurrentRender {
                self.resolve_selected_destination_depth(wanted_depth);
            }
            return selected;
        }
        let settled = self.reconciled_held(demand_sync, row_change);
        if steps.is_empty()
            && wanted_depth == self.target_depth()
            && matches!(self.motion, GridMotion::Settled)
            && settled.needs_motion_from(&self.held)
        {
            self.queue_row_resize(settled);
            return selected;
        } else if steps.is_empty()
            && wanted_depth == self.target_depth()
            && matches!(self.motion, GridMotion::Settled)
        {
            if self.held != settled {
                self.layout_admission.take();
            }
            self.held = settled;
        }
        self.queue_with_depth(steps, wanted_depth, DestinationDepthStatus::Resolved);
        selected
    }

    /// Remove retired groups without changing the identities of empty cells.
    fn remove_departed(
        arrangement: &mut Vec<Slot<Id>>,
        live: &[Id],
        steps: &mut Vec<Vec<Slot<Id>>>,
    ) {
        while let Some(index) = arrangement.iter().position(|slot| match slot {
            Slot::Group(id) => !live.contains(id),
            Slot::Empty(_) => false,
        }) {
            Self::close(arrangement, index, steps);
        }
    }

    /// Keep each candidate's summary and empty slots while assigning detail ranks.
    fn ranked_candidate(
        &self,
        target: &[Slot<Id>],
        base: &ColumnLayout,
        columns: usize,
    ) -> Vec<Slot<Id>> {
        self.column_ranks.arrange(
            target,
            &base.column_capacities(target.len(), columns),
            base.summary_depth,
        )
    }

    /// Changed render rows release retained height before the grid divides its columns.
    fn reconciled_held(&self, sync: DemandSync, change: RowDemandChange) -> HeldCellLayout {
        match (sync, change) {
            (DemandSync::CurrentRender, RowDemandChange::Changed) => self.current_demands_held(),
            _ => self.settled_held(),
        }
    }

    /// A reassigned tile receives its own measured demand at the destination.
    fn current_demands_held(&self) -> HeldCellLayout {
        HeldCellLayout {
            rows:          cell_wants(&self.demands, &self.slots, &self.settings),
            focused:       self.focused_cell(),
            summary_span:  self.wanted_span(),
            summary_depth: self.depth,
        }
    }

    /// Queue a resize from the drawn source, then install its measured destination.
    fn queue_row_resize(&mut self, destination: HeldCellLayout) {
        self.queue_with_depth(
            vec![self.slots.clone()],
            destination.summary_depth,
            DestinationDepthStatus::Resolved,
        );
        self.held = destination;
        self.layout_admission.take();
    }

    /// Which of `live` the grid can actually give a cell to: the ones
    /// already holding one, plus as many of the rest as there is room
    /// to open.
    ///
    /// Settled before anything closes, because a command the grid has
    /// no room for is left out of the order entirely. Left in, it would
    /// stop the order at its own place and send every cell behind it
    /// through a close and an open to make way for a cell that never
    /// opens.
    fn admitted(&self, arrangement: &[Slot<Id>], live: Vec<Id>, growth: TileGrowth) -> Vec<Id> {
        let mut spare = arrangement
            .iter()
            .filter(|slot| matches!(slot, Slot::Empty(_)))
            .count();
        let mut count = spare;
        let mut retained = Vec::new();
        let all_fit = self.fits(arrangement.len() + TABLE_CELL, growth);
        for slot in arrangement {
            if let Slot::Group(id) = slot
                && (all_fit || self.fits(count + TABLE_CELL + 1, growth))
            {
                retained.push(id);
                count += 1;
            }
        }
        live.into_iter()
            .filter(|id| {
                if retained.contains(&id) {
                    return true;
                }
                if arrangement
                    .iter()
                    .any(|slot| matches!(slot, Slot::Group(held) if held == id))
                {
                    return false;
                }
                if spare > 0 {
                    spare -= 1;
                    return true;
                }
                if self.fits(count + TABLE_CELL + 1, growth) {
                    count += 1;
                    return true;
                }
                false
            })
            .collect()
    }

    /// Push the step that closes the cell at `index`.
    ///
    /// The cell goes and the grid comes together over the space it
    /// held: what stood above it and what stood below meet, every cell
    /// after it moving up one place at once. Keying the cells by slot
    /// is what makes that a single travel each rather than contents
    /// shuffling between cells that never moved.
    ///
    /// The hole is not walked to the end of the grid a neighbour at a
    /// time, which is what this used to do. Every swap along the way
    /// drew the hole travelling down through the cell travelling up --
    /// two boxes crossing, where the eye was looking for one closing.
    fn close(arrangement: &mut Vec<Slot<Id>>, index: usize, steps: &mut Vec<Vec<Slot<Id>>>) {
        let _ = arrangement.remove(index);
        steps.push(arrangement.clone());
    }

    /// Open an empty cell at the end, unless the grid it would make no
    /// longer fits.
    ///
    /// Refusing beats filling the pane with cells too small to carry a
    /// border and a row: the grid stops growing at the point the
    /// terminal stops being able to show it.
    pub(super) fn add(&mut self, growth: TileGrowth) {
        if self.open_waiting_commands_in_current_motion() {
            return;
        }
        let mut arrangement = self.target();
        if !self.fits(arrangement.len() + TABLE_CELL + 1, growth) {
            return;
        }
        arrangement.push(Slot::Empty(self.next_slot));
        self.next_slot = self.next_slot.saturating_add(1);
        self.queue(vec![arrangement]);
    }

    /// A requested opening serves commands already waiting for their cells.
    fn open_waiting_commands_in_current_motion(&mut self) -> bool {
        if !matches!(self.motion, GridMotion::Moving(_)) || self.pending.is_empty() {
            return false;
        }
        let target = self.target();
        if target.len() <= self.slots.len() {
            return false;
        }
        let mut preceding = &self.slots;
        for step in &self.pending {
            if !preceding.iter().all(|slot| step.slots.contains(slot))
                || step
                    .slots
                    .iter()
                    .any(|slot| !preceding.contains(slot) && matches!(slot, Slot::Empty(_)))
            {
                return false;
            }
            preceding = &step.slots;
        }
        let progress = self.motion_heights.progress;
        let drawn = self.drawing_at(self.area, self.growth, progress);
        self.pending.clear();
        self.complete_arrangement(target, self.depth);
        self.resolve_key_destination_depth();
        if !self.motion_heights.piece_heights.is_empty() {
            let next = self.drawing_at_with_height_snap(
                self.area,
                self.growth,
                progress,
                &HeightSnap::Off,
            );
            self.motion_heights.piece_heights = next
                .pieces
                .iter()
                .map(|piece| {
                    let placement = &piece.placement;
                    drawn
                        .pieces
                        .iter()
                        .map(|piece| &piece.placement)
                        .find(|previous| {
                            previous.content == placement.content
                                && previous.frame.clip().x == placement.frame.clip().x
                        })
                        .map_or(1, |previous| previous.frame.clip().height)
                })
                .collect();
        }
        true
    }

    /// Close an empty cell: the focused one when focus is on one,
    /// otherwise the last one `+` opened.
    ///
    /// Only an empty cell goes. The cells carrying commands are the
    /// display itself, so `-` undoes `+` rather than hiding a running
    /// build, and the summary is never removable at all. Falling back to
    /// the last empty cell is what keeps `+` and `-` a pair from the
    /// summary, where focus starts and where it returns.
    ///
    /// The cell leaves the way a finished command's does, through
    /// [`Self::close`], so taking one out of the middle closes the grid
    /// over it rather than leaving a hole behind to travel.
    pub(super) fn remove(&mut self) {
        let mut arrangement = self.target();
        let Some(index) = self.removable(&arrangement) else {
            return;
        };
        let mut steps = Vec::new();
        Self::close(&mut arrangement, index, &mut steps);
        self.queue(steps);
    }

    /// Which cell `-` takes out of `arrangement`, or `None` when it
    /// holds no empty one.
    fn removable(&self, arrangement: &[Slot<Id>]) -> Option<usize> {
        if let Focus::Cell(slot @ Slot::Empty(_)) = &self.focus
            && let Some(index) = arrangement.iter().position(|held| held == slot)
        {
            return Some(index);
        }
        arrangement
            .iter()
            .rposition(|slot| matches!(*slot, Slot::Empty(_)))
    }

    /// The arrangement the grid is headed for: the last step queued, or
    /// what it is showing when nothing is queued.
    pub(super) fn target(&self) -> Vec<Slot<Id>> {
        self.pending
            .back()
            .map_or_else(|| self.slots.clone(), |step| step.slots.clone())
    }

    /// Summary depth at the end of the queued arrangement.
    pub(super) fn target_depth(&self) -> usize {
        self.pending.back().map_or(self.depth, |step| step.depth)
    }

    /// Queue `steps`, starting the first one when nothing is in flight.
    ///
    /// One scan's worth of change is spread over
    /// [`TileSettings::animation_millis`] however many steps it takes,
    /// down to [`TileSettings::min_step_millis`] a step, so a single cell
    /// closing keeps the full unhurried travel and a burst of them runs
    /// at one steady pace instead of dragging. Past
    /// [`TileSettings::max_pending_steps`] the grid
    /// gives the sequence up and settles the rest in one move: a whole
    /// suite finishing at once would take longer to play through than
    /// anyone would watch.
    pub(super) fn queue(&mut self, steps: Vec<Vec<Slot<Id>>>) {
        let final_slots = steps.last().cloned().unwrap_or_else(|| self.target());
        let wants = cell_wants(&self.demands, &final_slots, &self.settings);
        let wanted = summary_depth(self.area, &wants, self.growth, &self.settings);
        self.queue_with_depth(
            steps,
            wanted,
            DestinationDepthStatus::AwaitingMeasuredWidths,
        );
    }

    /// Queue arrangements with the summary depth each one ends at.
    ///
    /// A slot move and its depth change share one step. With no slot move,
    /// each depth unit remains its own step.
    pub(super) fn queue_with_depth(
        &mut self,
        steps: Vec<Vec<Slot<Id>>>,
        wanted: usize,
        final_depth_status: DestinationDepthStatus,
    ) {
        let start_slots = self.target();
        let final_slots = steps.last().cloned().unwrap_or_else(|| self.target());
        let headed = self.target_depth();
        let mut depth = headed;
        let mut moves = Vec::new();
        if steps.is_empty() {
            while depth != wanted {
                if depth > wanted {
                    depth -= 1;
                } else {
                    depth += 1;
                }
                moves.push((start_slots.clone(), depth, DestinationDepthStatus::Resolved));
            }
        } else {
            let step_count = steps.len();
            for (index, slots) in steps.into_iter().enumerate() {
                let final_step = index + 1 == step_count;
                depth = if final_step {
                    wanted
                } else {
                    summary_depth(
                        self.area,
                        &cell_wants(&self.demands, &slots, &self.settings),
                        self.growth,
                        &self.settings,
                    )
                };
                let depth_status = if final_step {
                    final_depth_status
                } else {
                    DestinationDepthStatus::Resolved
                };
                moves.push((slots, depth, depth_status));
            }
        }
        moves.retain(|(slots, depth, _)| {
            queued_cells_keep_endpoint_columns(
                &QueuedArrangement {
                    slots:         &start_slots,
                    summary_depth: headed,
                },
                &QueuedArrangement {
                    slots:         &final_slots,
                    summary_depth: wanted,
                },
                &QueuedArrangement {
                    slots,
                    summary_depth: *depth,
                },
                self.growth,
                self.area,
                &self.settings,
            )
        });
        self.queue_steps(moves);
    }

    /// Give the active and queued destinations their current rendered demands.
    pub(super) fn resolve_key_destination_depth(&mut self) {
        let wanted = summary_depth(
            self.area,
            &cell_wants(&self.demands, &self.slots, &self.settings),
            self.growth,
            &self.settings,
        );
        self.resolve_selected_destination_depth(wanted);
    }

    /// Resolve the active destination from candidate measurements.
    fn resolve_selected_destination_depth(&mut self, wanted: usize) {
        let GridMotion::Moving(transition) = &mut self.motion else {
            return;
        };
        transition.depth_status = DestinationDepthStatus::Resolved;
        if self.depth != wanted {
            self.layout_admission.take();
        }
        self.depth = wanted;
        let held = self.settled_held();
        if self.held != held {
            self.layout_admission.take();
        }
        self.held = held;
        let final_step = self.pending.len().saturating_sub(1);
        for (index, step) in self.pending.iter_mut().enumerate() {
            let depth = if index == final_step {
                wanted
            } else {
                summary_depth(
                    self.area,
                    &cell_wants(&self.demands, &step.slots, &self.settings),
                    self.growth,
                    &self.settings,
                )
            };
            if step.depth != depth {
                self.layout_admission.take();
                step.depth = depth;
            }
        }
    }

    /// Fold measured empty-cell handovers into the motion already drawing them.
    fn fold_rendered_claims(&mut self) {
        if !matches!(self.motion, GridMotion::Moving(_)) {
            return;
        }
        let mut preceding = &self.slots;
        let mut claimed_steps = Vec::new();
        let mut handovers = Vec::new();
        for (index, step) in self.pending.iter().enumerate() {
            let only_claims = preceding.len() == step.slots.len()
                && preceding
                    .iter()
                    .zip(&step.slots)
                    .all(|(before, after)| before == after || claims(before, after));
            if only_claims {
                let start = handovers.len();
                for (before, after) in preceding.iter().zip(&step.slots) {
                    if let (Slot::Empty(_), Slot::Group(id)) = (before, after) {
                        handovers.push((before.clone(), id.clone()));
                    }
                }
                if start < handovers.len() {
                    claimed_steps.push(index);
                }
            }
            preceding = &step.slots;
        }
        for (empty, id) in handovers {
            self.claim_moving_empty(&empty, &id);
        }
        let mut index = 0;
        self.pending.retain(|_| {
            let keep = !claimed_steps.contains(&index);
            index += 1;
            keep
        });
    }

    /// Replace the same empty identity wherever a running motion carries it.
    fn claim_moving_empty(&mut self, empty: &Slot<Id>, id: &Id) -> bool {
        let GridMotion::Moving(transition) = &mut self.motion else {
            return false;
        };
        self.layout_admission.take();
        let claim = |slots: &mut [Slot<Id>]| {
            for slot in slots {
                if slot == empty {
                    *slot = Slot::Group(id.clone());
                }
            }
        };
        claim(&mut transition.from);
        claim(&mut self.slots);
        for step in &mut self.pending {
            claim(&mut step.slots);
        }
        if self.focus == Focus::Cell(empty.clone()) {
            self.focus = Focus::Cell(Slot::Group(id.clone()));
        }
        true
    }

    /// Queue arrangements paired with their summary depth.
    fn queue_steps(&mut self, steps: Vec<(Vec<Slot<Id>>, usize, DestinationDepthStatus)>) {
        if steps.is_empty() {
            return;
        }
        self.layout_admission.take();
        let millis = u64::try_from(steps.len())
            .ok()
            .and_then(|count| self.settings.animation_millis.checked_div(count))
            .unwrap_or(self.settings.animation_millis)
            .max(self.settings.min_step_millis);
        self.pending
            .extend(steps.into_iter().map(|(slots, depth, depth_status)| Step {
                slots,
                depth,
                millis,
                depth_status,
            }));
        if self.pending.len() > self.settings.max_pending_steps
            && let Some(last) = self.pending.pop_back()
        {
            self.pending.clear();
            self.pending.push_back(Step {
                millis: self.settings.animation_millis,
                ..last
            });
        }
        if matches!(self.motion, GridMotion::Settled) {
            self.advance();
        }
    }

    /// Move into the next queued step, or settle when there is none.
    ///
    /// The units the step leaves are worked out here rather than by the
    /// caller, so a step that only re-divides a column and a step that
    /// moves cells land the same way: the arrangement being left keeps
    /// the units it was drawn at, and the one arriving takes whatever
    /// the current demands and focus come to.
    pub(super) fn advance(&mut self) {
        self.layout_admission.take();
        let drawn_held = self.drawn_held();
        let Some(step) = self.pending.pop_front() else {
            self.motion_heights = MotionHeightPath::default();
            self.motion = GridMotion::Settled;
            self.held = drawn_held;
            self.last_settled_geometry = LastSettledCellGeometry::NoCellsFrame;
            return;
        };
        let was_settled = matches!(self.motion, GridMotion::Settled);
        let last_settled_geometry = std::mem::take(&mut self.last_settled_geometry);
        let source = match (was_settled, last_settled_geometry) {
            (true, LastSettledCellGeometry::Drawn { area, growth, grid })
                if area == self.area
                    && growth == self.growth
                    && grid.is_current_endpoint(self.area, self.growth, &self.settings) =>
            {
                grid
            },
            _ => self.resolved_grid(self.area, &drawn_held, self.growth),
        };
        let source = self.last_drawn_motion_source(source, &step.slots);
        self.motion_heights = MotionHeightPath::default();
        let previous = self.complete_arrangement(step.slots, step.depth);
        self.motion = GridMotion::Moving(Transition {
            from:         previous,
            held:         drawn_held,
            source:       Box::new(source),
            started:      self.motion_clock.time(),
            millis:       step.millis,
            depth_status: step.depth_status,
        });
    }

    /// Install an arrival and settle its identity-dependent state against the slots it left.
    fn complete_arrangement(&mut self, slots: Vec<Slot<Id>>, depth: usize) -> Vec<Slot<Id>> {
        self.layout_admission.take();
        self.retargeted_destination = RetargetedMotionDestination::Unconstrained;
        let previous = std::mem::replace(&mut self.slots, slots);
        self.depth = depth;
        self.settle_focus(&previous);
        self.held = if !self.column_ranks.keeps_source_order() && previous != self.slots {
            self.current_demands_held()
        } else {
            self.settled_held()
        };
        previous
    }

    /// Keep the drawn heights when a queued key follows a column's motion.
    fn last_drawn_motion_source(&self, mut source: Grid, next_slots: &[Slot<Id>]) -> Grid {
        if self.motion_heights.piece_heights.is_empty()
            || self.motion_heights.area != self.area
            || self.motion_heights.growth != self.growth
        {
            return source;
        }
        let drawing = self.drawing_at(self.area, self.growth, self.motion_heights.progress);
        if drawing.column_bands != source.columns {
            return source;
        }
        let contents = cells(&self.slots);
        let mut panes = Vec::with_capacity(contents.len());
        for (content, pane) in &contents {
            let mut pieces = drawing
                .pieces
                .iter()
                .filter(|piece| &piece.placement.content == content);
            let Some(piece) = pieces.next() else {
                return source;
            };
            let frame = piece.placement.frame;
            let survives = pane
                .checked_sub(TABLE_CELL + 1)
                .and_then(|index| self.slots.get(index))
                .is_none_or(|slot| next_slots.contains(slot));
            if pieces.next().is_some()
                || frame.shift() != 0
                || (survives && frame.clip().height < source.rules.min_tile_height.get())
                || source.cell(*pane).is_none_or(|endpoint| {
                    frame.clip().x != endpoint.x || frame.clip().width != endpoint.width
                })
            {
                return source;
            }
            panes.push(ResolvedPane {
                pane: *pane,
                area: frame.clip(),
            });
        }
        if drawing.pieces.iter().any(|piece| {
            !contents
                .iter()
                .any(|(content, _)| content == &piece.placement.content)
                && draw::has_visible_body_row(piece.placement.frame)
        }) {
            return source;
        }
        source.resolved = ResolvedPaneLayout::new(panes);
        source
    }

    /// Re-divide the column focus just landed in or left, when the
    /// change asks for one.
    ///
    /// Queued at [`TileSettings::focus_animation_millis`] rather than through
    /// [`Self::queue`]: the ring is a key the developer is already
    /// pressing again, and the full travel a cell opening gets would
    /// leave the grid settling behind them.
    fn resize_for_focus(&mut self) {
        if matches!(self.motion, GridMotion::Moving(_)) || self.settled_held() == self.held {
            return;
        }
        self.pending.push_back(Step {
            slots:        self.slots.clone(),
            depth:        self.depth,
            millis:       self.settings.focus_animation_millis,
            depth_status: DestinationDepthStatus::Resolved,
        });
        self.advance();
    }

    /// Keep the ring on a cell that is still there and hand it back to
    /// the summary when it is not.
    ///
    /// The one cell that changes identity without going anywhere is an
    /// empty one a command has just claimed. The developer opened that
    /// cell to watch for exactly this, so the ring stays on it; every
    /// other way a slot can vanish is the cell itself leaving.
    ///
    /// Except a cell that closed to let the order through, which is
    /// coming back a step or two later. The command is still running
    /// and still the one being watched, so the ring waits for it rather
    /// than dropping to the summary and making the developer find it
    /// again. [`Self::focused_cell`] already answers `FocusLocation::Departing` while the
    /// slot is off the grid, so nothing is drawn holding it meanwhile.
    fn settle_focus(&mut self, previous: &[Slot<Id>]) {
        let Focus::Cell(slot) = &self.focus else {
            return;
        };
        if self.slots.contains(slot) {
            return;
        }
        if let Slot::Group(id) = slot
            && self.demands.holds(id)
        {
            return;
        }
        self.focus = previous
            .iter()
            .position(|held| held == slot)
            .and_then(|index| self.slots.get(index))
            .filter(|taken| claims(slot, taken))
            .map_or(Focus::Summary, |taken| Focus::Cell(taken.clone()));
    }

    /// Whether a grid step is in flight or queued, so cell frames can still change place.
    #[must_use]
    pub(crate) fn has_pending_motion(&self) -> bool {
        !matches!(self.motion, GridMotion::Settled) || !self.pending.is_empty()
    }

    /// Report active or queued motion for application render tests.
    #[doc(hidden)]
    #[must_use]
    pub fn has_pending_motion_for_test(&self) -> bool { self.has_pending_motion() }

    /// Hold active and later motion at half progress for render tests.
    /// Keep the area and layout rules unchanged while motion is held.
    #[doc(hidden)]
    pub const fn hold_motion_at_half_for_test(&mut self) {
        self.motion_clock = MotionClock::HeldAtHalf;
    }

    /// Set zero-duration motion steps for tests that advance the grid through `tick()`.
    #[doc(hidden)]
    pub const fn set_instant_motion_for_test(&mut self) {
        self.motion_clock = MotionClock::Elapsed;
        self.settings.animation_millis = 0;
        self.settings.min_step_millis = 0;
        self.settings.focus_animation_millis = 0;
    }

    /// Play every queued step at once, for tests that care where the
    /// grid ends up rather than how it gets there -- a render golden
    /// among them, since each step otherwise runs for as long as its
    /// travel takes on the wall clock.
    #[doc(hidden)]
    pub fn settle_for_test(&mut self) {
        self.layout_admission.take();
        while !self.pending.is_empty() {
            self.advance();
        }
        self.motion = GridMotion::Settled;
        self.last_settled_geometry = LastSettledCellGeometry::NoCellsFrame;
        self.motion_heights = MotionHeightPath::default();
    }

    /// Make a multi-step test transition run directly between its endpoints.
    #[cfg(test)]
    pub(in crate::tiles) const fn collapse_queued_changes_for_test(&mut self) {
        self.settings.max_pending_steps = 1;
    }

    /// Complete only the active motion so tests can inspect each queued arrival.
    #[cfg(test)]
    pub(in crate::tiles) fn finish_motion_for_test(&mut self) { self.advance(); }

    /// Read a motion's clock without sampling elapsed time.
    #[cfg(test)]
    pub(in crate::tiles) const fn motion_timing_for_test(&self) -> MotionTiming {
        match &self.motion {
            GridMotion::Settled => MotionTiming::Settled,
            GridMotion::Moving(transition) => MotionTiming::Active {
                started: transition.started,
                millis:  transition.millis,
            },
        }
    }

    /// Exact framed summary demand at the active destination.
    #[cfg(test)]
    pub(in crate::tiles) fn destination_summary_demand_for_test(&self) -> u16 {
        self.held
            .rows
            .first()
            .copied()
            .unwrap_or_default()
            .exact_framed()
    }

    /// Retain a destination measured by the current render fixture.
    #[cfg(test)]
    pub(in crate::tiles) fn retain_measured_destination_for_test(&mut self) {
        let grid = self.resolved_grid(self.area, &self.drawn_held(), self.growth);
        let contents = cells(&self.slots);
        let row_use = grid
            .resolved
            .panes
            .iter()
            .map(|pane| {
                let content = &contents[pane.pane.saturating_sub(TABLE_CELL)].0;
                let area = draw::content_area(frame_inner(pane.area));
                DestinationRowUse {
                    drawn: frame_painted_rows(&self.frame_row_usage, content, area),
                    kept:  self.frame_rows_kept(content, area),
                }
            })
            .collect();
        self.retargeted_destination = RetargetedMotionDestination::Filled {
            area: grid.area,
            growth: self.growth,
            rows: cell_wants(&self.demands, &self.slots, &self.settings),
            columns: grid.columns,
            span: grid.span,
            panes: grid.resolved.panes,
            row_use,
        };
    }

    /// Whether a filled destination remains retained for this motion.
    #[cfg(test)]
    pub(in crate::tiles) const fn has_retargeted_destination_for_test(&self) -> bool {
        matches!(
            self.retargeted_destination,
            RetargetedMotionDestination::Filled { .. }
        )
    }

    /// Record a settled one-column fixture's shared spans.
    #[cfg(test)]
    pub(in crate::tiles) fn record_settled_spans_for_test(&mut self, spans: &[u16]) {
        let mut grid = self.resolved_grid(self.area, &self.drawn_held(), self.growth);
        let mut top = self.area.top();
        let panes = spans
            .iter()
            .enumerate()
            .map(|(index, &span)| {
                let area = Rect {
                    y: top,
                    height: span.saturating_add(1),
                    ..self.area
                };
                top = top.saturating_add(span);
                ResolvedPane {
                    pane: index.saturating_add(TABLE_CELL),
                    area,
                }
            })
            .collect();
        assert_eq!(top, self.area.bottom().saturating_sub(1));
        grid.resolved = ResolvedPaneLayout::new(panes);
        self.last_settled_geometry = LastSettledCellGeometry::Drawn {
            area: self.area,
            growth: self.growth,
            grid,
        };
    }

    /// Move focus one cell in `direction`, staying put at the edges.
    ///
    /// The grid is ragged -- a column can hold fewer cells than the one
    /// beside it -- so a sideways step keeps the row it can and lands
    /// on the bottom cell of a shorter column rather than refusing to
    /// move at all.
    ///
    /// A summary widened over the next columns heads each of them as
    /// well as its own, so up from the top of one of them reaches it,
    /// and a sideways step from it goes on to the first column it does
    /// not cover.
    pub(super) fn focus_step(&mut self, direction: Direction, growth: TileGrowth) {
        if self.display() == GridDisplay::SummaryAlone {
            return;
        }
        let FocusLocation::Cell(cell) = self.focused_cell() else {
            return;
        };
        let lanes = self
            .resolved_grid(self.area, &self.drawn_held(), growth)
            .lanes();
        let Some((column, row)) = lanes.iter().enumerate().find_map(|(column, lane)| {
            lane.iter()
                .position(|&held| held == cell)
                .map(|row| (column, row))
        }) else {
            return;
        };
        let landing = |column: usize, row: usize| {
            lanes
                .get(column)
                .and_then(|lane| lane.get(row.min(lane.len().saturating_sub(1))))
                .copied()
                .filter(|&landed| landed != cell)
        };
        let next = match direction {
            Direction::Left => (0..column).rev().find_map(|to| landing(to, row)),
            Direction::Right => {
                (column.saturating_add(1)..lanes.len()).find_map(|to| landing(to, row))
            },
            Direction::Up => (0..row).rev().find_map(|above| landing(column, above)),
            Direction::Down => (row.saturating_add(1)..lanes[column].len())
                .find_map(|below| landing(column, below)),
        };
        let Some(next) = next else {
            return;
        };
        self.focus = self.focus_at(next);
        self.resize_for_focus();
    }

    /// Take the focus ring one cell along the grid's own order, the
    /// way Tab asks for it, wrapping at either end.
    ///
    /// Where the arrows read the grid as rows and columns -- a column
    /// to the left, the cell above -- this reads it as the list it is
    /// numbered as: the summary, then every command's cell in turn,
    /// then back to the summary. Reports whether it took the step, so
    /// the framework knows the key was spent here rather than on the
    /// pane cycle.
    pub fn cycle_focus(&mut self, direction: CycleDirection) -> bool {
        if self.display() == GridDisplay::SummaryAlone {
            return false;
        }
        let last = self.count();
        let FocusLocation::Cell(cell) = self.focused_cell() else {
            return false;
        };
        let next = match direction {
            CycleDirection::Next if cell >= last => TABLE_CELL,
            CycleDirection::Next => cell.saturating_add(1),
            CycleDirection::Prev if cell <= TABLE_CELL => last,
            CycleDirection::Prev => cell.saturating_sub(1),
        };
        self.focus = self.focus_at(next);
        self.resize_for_focus();
        true
    }

    /// The cell number focus rests on, or its departure from the arrangement.
    pub fn focused_cell(&self) -> FocusLocation {
        match &self.focus {
            Focus::Summary => FocusLocation::Cell(TABLE_CELL),
            Focus::Cell(slot) => {
                cell_of(&self.slots, slot).map_or(FocusLocation::Departing, FocusLocation::Cell)
            },
        }
    }

    /// What focus becomes on landing at cell `index`, left where it is
    /// when the grid has no such cell.
    fn focus_at(&self, index: usize) -> Focus<Id> {
        if index == TABLE_CELL {
            return Focus::Summary;
        }
        index
            .checked_sub(TABLE_CELL + 1)
            .and_then(|position| self.slots.get(position))
            .map_or_else(|| self.focus.clone(), |slot| Focus::Cell(slot.clone()))
    }

    /// Put focus on cell `index`, leaving it where it is when the grid
    /// has no such cell.
    pub fn focus_cell(&mut self, index: usize) {
        if self.display() == GridDisplay::SummaryAlone {
            return;
        }
        self.focus = self.focus_at(index);
        self.resize_for_focus();
    }

    /// Resolve content in the current slots without using painted geometry.
    #[must_use]
    pub fn cell_index(&self, content: &TileContent<Id>) -> CellIndex {
        match content {
            TileContent::Summary => CellIndex::Current(TABLE_CELL),
            TileContent::Group(id) => cell_of(&self.slots, &Slot::Group(id.clone()))
                .map_or(CellIndex::Missing, CellIndex::Current),
            TileContent::Empty(index) => index
                .checked_sub(TABLE_CELL + 1)
                .and_then(|position| self.slots.get(position))
                .filter(|slot| matches!(slot, Slot::Empty(_)))
                .map_or(CellIndex::Missing, |_| CellIndex::Current(*index)),
        }
    }

    /// The current cell under `pos` in the last painted body.
    /// Before the first paint, use the current drawing allocation.
    /// Retired pieces and points outside painted pieces return `None`.
    pub fn cell_at(&self, pos: Position) -> Option<usize> {
        match self.cell_hit(pos) {
            CellHit::Current { index, .. } => Some(index),
            CellHit::Missed | CellHit::Retired => None,
        }
    }

    /// Whether every cell of a `count`-cell grid would be big enough to
    /// draw in the rect the last frame used.
    pub(super) fn fits(&self, count: usize, growth: TileGrowth) -> bool {
        if !fits(self.area, count, growth, &self.settings) {
            return false;
        }
        if self.settings.summary_row_allocation == SummaryRowAllocation::Shared {
            return true;
        }
        let ColumnPlan::Columns(plan) = column_layout(count, 1, growth, self.area, &self.settings)
        else {
            return false;
        };
        let mut rows = vec![self.settings.demanded_rows(0); count];
        rows[0] = self.settings.demanded_rows(self.demands.summary);
        let held = HeldCellLayout {
            rows,
            focused: FocusLocation::Departing,
            summary_span: if growth.widen_summary {
                summary_span(
                    self.area,
                    plan.columns.widths.len(),
                    self.demands.summary_width,
                )
            } else {
                1
            },
            summary_depth: 1,
        };
        matches!(
            plan.for_summary(self.area, &held, &self.settings),
            ColumnPlan::Columns(_)
        )
    }

    /// Whether every arrangement that may still be drawn fits in `area`.
    pub(super) fn holds_in(&self, area: Rect, growth: TileGrowth) -> bool {
        let admission = self
            .layout_admission
            .get_or_init(|| self.check_admission(area, growth));
        if admission.area == area
            && admission.rules == EndpointLayoutRules::new(growth, &self.settings)
        {
            admission.fits
        } else {
            self.check_admission(area, growth).fits
        }
    }

    /// Stamp a changed arrangement once, preserving concurrent read-only access.
    fn check_admission(&self, area: Rect, growth: TileGrowth) -> CheckedLayoutAdmission {
        #[cfg(test)]
        self.admission_checks.fetch_add(1, AtomicOrdering::Relaxed);
        CheckedLayoutAdmission {
            area,
            rules: EndpointLayoutRules::new(growth, &self.settings),
            fits: self.check_arrangements(area, growth),
        }
    }

    /// Validate changed arrangements, borrowing held row demands when available.
    fn check_arrangements(&self, area: Rect, growth: TileGrowth) -> bool {
        let arrangement_fits = |slots: &[Slot<Id>], depth: usize, held: &HeldCellLayout| {
            let ColumnPlan::Columns(plan) = column_layout(
                slots.len() + TABLE_CELL,
                depth,
                growth,
                area,
                &self.settings,
            ) else {
                return false;
            };
            let measured;
            let rows = if held.rows.len() == slots.len() + TABLE_CELL {
                &held.rows
            } else {
                measured = cell_wants(&self.demands, slots, &self.settings);
                &measured
            };
            let span = if growth.widen_summary {
                summary_span(area, plan.columns.widths.len(), self.demands.summary_width)
                    .max(held.summary_span)
            } else {
                1
            };
            matches!(
                plan.for_summary_rows(area, rows, span, &self.settings),
                ColumnPlan::Columns(_)
            )
        };
        arrangement_fits(&self.slots, self.depth, &self.held)
            && match &self.motion {
                GridMotion::Settled => true,
                GridMotion::Moving(transition) => {
                    transition
                        .source
                        .is_current_endpoint(area, growth, &self.settings)
                        && arrangement_fits(
                            &transition.from,
                            transition.held.summary_depth,
                            &transition.held,
                        )
                },
            }
            && self
                .pending
                .iter()
                .all(|step| arrangement_fits(&step.slots, step.depth, &HeldCellLayout::default()))
    }

    /// The one display state shared by drawing, hit-testing and focus movement.
    pub(in crate::tiles) fn display(&self) -> GridDisplay {
        if self.holds_in(self.area, self.growth) {
            self.held_display
        } else {
            GridDisplay::SummaryAlone
        }
    }

    /// How far through the current transition the grid is, on the
    /// [`PROGRESS_SCALE`] scale. A settled grid is fully through.
    pub(in crate::tiles) fn progress(&self) -> u32 {
        let GridMotion::Moving(transition) = &self.motion else {
            return PROGRESS_SCALE;
        };
        match self.motion_clock {
            MotionClock::HeldAtHalf => PROGRESS_SCALE / 2,
            MotionClock::Elapsed | MotionClock::Sampled(_) => travel_progress(
                self.motion_clock
                    .time()
                    .saturating_duration_since(transition.started),
                transition.millis,
            ),
        }
    }

    /// Every piece to draw this frame, in cell order.
    pub fn placements(&self, area: Rect, growth: TileGrowth) -> Vec<TilePlacement<Id>> {
        self.drawing(area, growth)
            .pieces
            .into_iter()
            .map(|piece| piece.placement)
            .collect()
    }

    /// Advance covered grid geometry without painting its cells.
    pub fn prepare_covered(
        &mut self,
        area: Rect,
        growth: TileGrowth,
        cells: &impl draw::TileCells<Id>,
    ) {
        draw::prepare_covered_grid(self, area, growth, cells);
    }

    /// Duration of one full cell travel.
    #[must_use]
    pub const fn cell_travel_duration(&self) -> Duration {
        Duration::from_millis(self.settings.animation_millis)
    }

    /// Paint one cell over the grid using its existing travel and cell painter.
    /// The returned allocation supports continuous reversal. Repaint stops at the endpoint.
    /// Clicks and pointer regions read this cell first, until the next body paint.
    pub fn draw_cell_view(
        &mut self,
        buffer: &mut Buffer,
        content: &TileContent<Id>,
        travel: CellTravel,
        cells: &impl draw::TileCells<Id>,
        mode: crate::ColorMode,
    ) -> (Rect, Repaint) {
        let progress = travel_progress(travel.elapsed, self.settings.animation_millis);
        let rect = lerp_rect(travel.from, travel.to, eased(progress)).intersection(buffer.area);
        let frame = PaneFrame::new(rect).with_focus(true);
        let identity = match content {
            TileContent::Summary => CellIdentity::Summary,
            TileContent::Group(id) => CellIdentity::Slot(Slot::Group(id.clone())),
            TileContent::Empty(index) => {
                CellIdentity::Slot(Slot::Empty(u64::try_from(*index).unwrap_or(u64::MAX)))
            },
        };
        let piece = TilePiece {
            identity,
            placement: TilePlacement {
                content: content.clone(),
                frame,
            },
            name: PieceName::Shown,
            height_snap: PieceHeightSnap::Settled,
        };
        if let LastPainted::Painted { full_screen, .. } = &mut self.last_painted {
            *full_screen = FullScreenPiece::Drawn(piece.clone());
        }
        let drawing = TileDrawing {
            pieces:       vec![piece],
            column_bands: Vec::new(),
        };
        let widths = vec![(content.clone(), frame.inner().width)];
        cells.prepare_frame(|| vec![(content.clone(), frame.inner())]);
        let mut demands = cells.demands(&widths);
        draw::add_readout_rows(&mut demands, &widths);
        for y in rect.top()..rect.bottom().min(buffer.area.bottom()) {
            for x in rect.left()..rect.right().min(buffer.area.right()) {
                if buffer.area.contains(Position::new(x, y)) {
                    buffer[(x, y)].reset();
                }
            }
        }
        draw::draw_placements(
            buffer,
            rect,
            &drawing,
            &TileMeasurements {
                demands: &demands,
                widths:  &widths,
            },
            TileGridContents::Shown,
            cells,
            mode,
        );
        (
            rect,
            if progress < PROGRESS_SCALE {
                Repaint::Needed
            } else {
                Repaint::NotNeeded
            },
        )
    }

    /// Summary clip rectangles painted by the most recent `draw_tile_grid` call.
    #[must_use]
    pub fn painted_summary_frames(&self) -> &[Rect] {
        match &self.last_painted {
            LastPainted::NeverPainted => &[],
            LastPainted::Painted { summary_frames, .. } => summary_frames,
        }
    }

    /// Commit the body that was painted. Status draws and polls never call this.
    pub(in crate::tiles) fn record_painted_body(
        &mut self,
        drawing: TileDrawing<Id>,
        contents: crate::TileGridContents,
        summary_frames: Vec<Rect>,
    ) {
        self.last_painted = LastPainted::Painted {
            visual: GridVisualState {
                drawing,
                contents,
                theme: crate::theme(),
                transparent: BackgroundTransparency::current(),
                tint: FocusedPaneTint::current(),
            },
            summary_frames,
            full_screen: FullScreenPiece::Absent,
        };
    }

    /// Resolve the topmost painted piece before letting input change focus.
    pub(in crate::tiles) fn cell_hit(&self, pos: Position) -> CellHit<Id> {
        let initial_drawing;
        let (drawing, full_screen) = match &self.last_painted {
            LastPainted::Painted {
                visual,
                full_screen,
                ..
            } => (&visual.drawing, full_screen),
            LastPainted::NeverPainted => {
                initial_drawing = self.drawing(self.area, self.growth);
                (&initial_drawing, &FullScreenPiece::Absent)
            },
        };
        let hit = |piece: &&TilePiece<Id>| {
            draw::has_visible_body_row(piece.placement.frame)
                && piece.placement.frame.clip().contains(pos)
        };
        let over = match full_screen {
            FullScreenPiece::Drawn(piece) => Some(piece).filter(hit),
            FullScreenPiece::Absent => None,
        };
        let Some(piece) = over.or_else(|| drawing.pieces.iter().rev().find(hit)) else {
            return CellHit::Missed;
        };
        let index = match &piece.identity {
            CellIdentity::Summary => TABLE_CELL,
            CellIdentity::Slot(slot) => {
                let Some(index) = cell_of(&self.slots, slot) else {
                    return CellHit::Retired;
                };
                index
            },
        };
        let content = match &piece.identity {
            CellIdentity::Summary => TileContent::Summary,
            CellIdentity::Slot(slot) => content_of(slot, index),
        };
        CellHit::Current {
            index,
            content,
            frame: piece.placement.frame,
        }
    }

    /// Visible content and title rectangles from the last painted current tiles.
    /// Borders and reserved readout rows do not belong to these rectangles.
    #[must_use]
    pub fn pointer_regions(&self) -> Vec<Rect> {
        let LastPainted::Painted {
            visual,
            full_screen,
            ..
        } = &self.last_painted
        else {
            return Vec::new();
        };
        let pieces = match full_screen {
            FullScreenPiece::Drawn(piece) => std::slice::from_ref(piece),
            FullScreenPiece::Absent => visual.drawing.pieces.as_slice(),
        };
        pieces
            .iter()
            .filter(|piece| draw::has_visible_body_row(piece.placement.frame))
            .filter(|piece| match &piece.identity {
                CellIdentity::Summary => true,
                CellIdentity::Slot(slot) => cell_of(&self.slots, slot).is_some(),
            })
            .flat_map(|piece| host::painted_regions(piece.placement.frame))
            .collect()
    }

    /// Every piece and column frame to draw at one reading of the
    /// transition clock.
    pub(in crate::tiles) fn drawing(&self, area: Rect, growth: TileGrowth) -> TileDrawing<Id> {
        self.drawing_at(area, growth, self.progress())
    }

    /// The summary filling an area whose cells do not fit.
    fn summary_alone_drawing(area: Rect) -> TileDrawing<Id> {
        TileDrawing {
            pieces:       vec![TilePiece {
                identity:    CellIdentity::Summary,
                placement:   TilePlacement {
                    content: TileContent::Summary,
                    frame:   PaneFrame::new(area).with_focus(true),
                },
                name:        PieceName::Shown,
                height_snap: PieceHeightSnap::Settled,
            }],
            column_bands: Vec::new(),
        }
    }

    /// The grid's pieces after its current arrangement has settled.
    fn settled_drawing(&self, settled: &Grid) -> TileDrawing<Id> {
        let focused = self.focused_cell();
        let pieces = cells(&self.slots)
            .into_iter()
            .filter_map(|(content, index)| {
                Some(TilePiece {
                    identity:    if index == TABLE_CELL {
                        CellIdentity::Summary
                    } else {
                        CellIdentity::Slot(self.slots[index - TABLE_CELL - 1].clone())
                    },
                    placement:   TilePlacement {
                        content,
                        frame: PaneFrame::new(settled.cell(index)?)
                            .with_focus(focused == FocusLocation::Cell(index)),
                    },
                    name:        PieceName::Shown,
                    height_snap: PieceHeightSnap::Settled,
                })
            })
            .collect();
        TileDrawing {
            pieces,
            column_bands: settled.columns.clone(),
        }
    }

    /// Both sides of each change to a fixed provider's integer geometry inputs.
    #[cfg(test)]
    pub(in crate::tiles) fn distinct_motion_steps_for_test(
        &self,
        area: Rect,
        growth: TileGrowth,
    ) -> Vec<u32> {
        let destination = self.resolved_grid(area, &self.drawn_held(), growth);
        let mut previous = None;
        let mut steps = vec![0, PROGRESS_SCALE];
        for raw in 0..=PROGRESS_SCALE {
            let drawing = self.drawing_from_destination(area, raw, &HeightSnap::Off, &destination);
            let geometry = drawing
                .pieces
                .iter()
                .map(|piece| {
                    let placement = &piece.placement;
                    (
                        placement.content.clone(),
                        placement.frame.rect(),
                        placement.frame.clip(),
                        placement.frame.shift(),
                    )
                })
                .collect::<Vec<_>>();
            if previous.as_ref() != Some(&geometry) {
                steps.extend([raw.saturating_sub(1), raw]);
                previous = Some(geometry);
            }
        }
        steps.sort_unstable();
        steps.dedup();
        steps
    }

    /// Every piece and column frame at an exact point in the transition.
    pub(in crate::tiles) fn drawing_at(
        &self,
        area: Rect,
        growth: TileGrowth,
        raw: u32,
    ) -> TileDrawing<Id> {
        let height_snap = if raw >= PROGRESS_SCALE || self.motion_heights.piece_heights.is_empty() {
            HeightSnap::Off
        } else if raw == self.motion_heights.progress {
            HeightSnap::Frame {
                row_usage: &self.frame_row_usage,
                path:      PieceHeightPath::DrawSelected(&self.motion_heights.piece_heights),
            }
        } else {
            HeightSnap::Frame {
                row_usage: &self.frame_row_usage,
                path:      PieceHeightPath::AdvanceFrom(&self.motion_heights.piece_heights),
            }
        };
        self.drawing_at_with_height_snap(area, growth, raw, &height_snap)
    }

    /// Draw one exact motion point with or without its content-aware height pass.
    pub(super) fn drawing_at_with_height_snap(
        &self,
        area: Rect,
        growth: TileGrowth,
        raw: u32,
        height_snap: &HeightSnap<'_, Id>,
    ) -> TileDrawing<Id> {
        if self.held_display == GridDisplay::SummaryAlone || !self.holds_in(area, growth) {
            return Self::summary_alone_drawing(area);
        }
        let settled = self.resolved_grid(area, &self.drawn_held(), growth);
        self.drawing_from_destination(area, raw, height_snap, &settled)
    }

    /// Use the destination already resolved with this measurement pass's rows.
    fn drawing_from_destination(
        &self,
        area: Rect,
        raw: u32,
        height_snap: &HeightSnap<'_, Id>,
        destination: &Grid,
    ) -> TileDrawing<Id> {
        let GridMotion::Moving(transition) = &self.motion else {
            return self.settled_drawing(destination);
        };
        let before = transition.source.as_ref();
        if !before.is_current_endpoint(area, self.growth, &self.settings) {
            return self.settled_drawing(destination);
        }

        let progress = eased(raw);
        let column_bands = column_bands(before, destination, progress);
        let turns = Turns::of(before, destination);
        let mut pieces = Vec::new();
        // The summary keeps cell one throughout, but the grid around it
        // resizes, so it still has somewhere to travel. Its rows move with
        // the cells under its moving edge and its width on its own turn, so
        // it changes height only over the columns it covers at both ends.
        moving_cell(
            before,
            destination,
            CellTransition::PresentAtBothEnds {
                before_cell: TABLE_CELL,
                after_cell:  TABLE_CELL,
            },
            eased(turns.covered(raw)),
            CellAppearance {
                identity: CellIdentity::Summary,
                content:  TileContent::Summary,
                focused:  self.focus == Focus::Summary,
            },
            &mut pieces,
        );
        for slot in union(&transition.from, &self.slots) {
            // A slot handed over in place is not a cell arriving and a
            // cell leaving, however it looks in the arrangement: the
            // cell stands where it stood and only its contents changed.
            // Taken at face value the pair would draw the old one
            // collapsing while a new one rose out of the column floor to
            // meet it, which is motion the grid never made.
            let (old, new) = (
                cell_of(&transition.from, &slot),
                cell_of(&self.slots, &slot),
            );
            let transition = match (old, new) {
                (None, Some(index))
                    if index
                        .checked_sub(TABLE_CELL + 1)
                        .and_then(|position| transition.from.get(position))
                        .is_some_and(|held| claims(held, &slot)) =>
                {
                    CellTransition::PresentAtBothEnds {
                        before_cell: index,
                        after_cell:  index,
                    }
                },
                (Some(index), None)
                    if index
                        .checked_sub(TABLE_CELL + 1)
                        .and_then(|position| self.slots.get(position))
                        .is_some_and(|taken| {
                            claims(&slot, taken) && !transition.from.contains(taken)
                        }) =>
                {
                    continue;
                },
                (Some(before_cell), Some(after_cell)) => CellTransition::PresentAtBothEnds {
                    before_cell,
                    after_cell,
                },
                (None, Some(after_cell)) => CellTransition::Arriving { after_cell },
                (Some(before_cell), None) => CellTransition::Departing { before_cell },
                (None, None) => continue,
            };
            let content = content_of(&slot, new.or(old).unwrap_or(TABLE_CELL));
            let piece_progress = if turns.covers(before, destination, transition) {
                eased(turns.covered(raw))
            } else {
                progress
            };
            moving_cell(
                before,
                destination,
                transition,
                piece_progress,
                CellAppearance {
                    identity: CellIdentity::Slot(slot.clone()),
                    content,
                    focused: self.focus == Focus::Cell(slot),
                },
                &mut pieces,
            );
        }
        let summary_reach = summary_reach(
            before,
            destination,
            &column_bands,
            eased(turns.summary(raw)),
        );
        let pieces = place_band_pieces(
            before,
            destination,
            &column_bands,
            summary_reach,
            pieces,
            height_snap,
        );
        TileDrawing {
            pieces,
            column_bands,
        }
    }

    /// Carry out one grid action: open or close a cell, or move the
    /// focus ring a step. `growth` decides how many cells each column
    /// holds, which decides whether a new cell still fits and where a
    /// step of the ring lands.
    pub fn apply(&mut self, action: TileAction, growth: TileGrowth) {
        self.set_layout(self.area, growth);
        match action {
            TileAction::Add => self.add(growth),
            TileAction::Remove => self.remove(),
            TileAction::FocusLeft => self.focus_step(Direction::Left, growth),
            TileAction::FocusRight => self.focus_step(Direction::Right, growth),
            TileAction::FocusUp => self.focus_step(Direction::Up, growth),
            TileAction::FocusDown => self.focus_step(Direction::Down, growth),
        }
    }
}

#[cfg(test)]
#[path = "tile_grid_tests.rs"]
mod tile_grid_tests;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;

    use ratatui::buffer::Buffer;
    use ratatui::style::Color;

    use crate::ColorMode;
    use crate::TileGridContents;
    use crate::draw_tile_grid;
    use crate::tiles::constants::COMPRESSED_TREE_ROWS;
    use crate::tiles::constants::FULL_TREE_ROWS;
    use crate::tiles::constants::MIN_TILE_HEIGHT;
    use crate::tiles::constants::NARROW_SUMMARY_ROWS;
    use crate::tiles::constants::NARROW_TREE_WIDTH;
    use crate::tiles::constants::SUMMARY_PREFERRED_WIDTH;
    use crate::tiles::constants::TILE_BORDER_ROWS;
    use crate::tiles::constants::TILE_ROWS_READOUT_HEIGHT;
    use crate::tiles::constants::WIDE_SUMMARY_ROWS;
    use crate::tiles::draw::StubCells;
    use crate::tiles::draw::TITLE_AREA;
    use crate::tiles::grid::tests::*;
    use crate::tiles::grid::*;

    struct ViewProbeCells {
        summary_demand: usize,
        summary_drawn:  u16,
        group_demand:   usize,
        group_drawn:    u16,
    }

    impl crate::TileCells<u32> for ViewProbeCells {
        fn summary_title(&self) -> &'static str { "summary" }

        fn demands(&self, _: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            TileDemands {
                summary:       self.summary_demand,
                summary_width: 0,
                groups:        vec![TileDemand {
                    id:   1,
                    rows: self.group_demand,
                }],
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            match content {
                TileContent::Summary => self.summary_drawn.min(area.height),
                TileContent::Group(_) => self.group_drawn.min(area.height),
                TileContent::Empty(_) => 0,
            }
        }

        fn draw(&self, _: &mut Buffer, _: &TileContent<u32>, _: Rect, _: Color) {}
    }

    struct SameFrameSummaryCells {
        alone_rows: usize,
    }

    impl crate::TileCells<u32> for SameFrameSummaryCells {
        fn summary_title(&self) -> &'static str { "summary" }

        fn demands(&self, widths: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            let summary_width = widths
                .iter()
                .find_map(|(content, width)| (*content == TileContent::Summary).then_some(*width))
                .unwrap_or_default();
            let summary = if summary_width < TEST_TILE_WIDTH {
                5
            } else {
                self.alone_rows
            };
            TileDemands {
                summary,
                summary_width: 0,
                groups: (1..=5).map(|id| TileDemand { id, rows: 1 }).collect(),
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            match content {
                TileContent::Summary if area.width < TEST_TILE_WIDTH => 5,
                TileContent::Summary => u16::try_from(self.alone_rows)
                    .unwrap_or(u16::MAX)
                    .min(area.height),
                TileContent::Group(_) | TileContent::Empty(_) => area.height,
            }
        }

        fn draw(&self, _: &mut Buffer, _: &TileContent<u32>, _: Rect, _: Color) {}
    }

    struct WidthDependentSummaryCells;

    impl crate::TileCells<u32> for WidthDependentSummaryCells {
        fn summary_title(&self) -> &'static str { "summary" }

        fn demands(&self, widths: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            let summary_width = widths
                .iter()
                .find_map(|(content, width)| (*content == TileContent::Summary).then_some(*width))
                .unwrap_or_default();
            TileDemands {
                summary:       if summary_width < TEST_TILE_WIDTH {
                    30
                } else {
                    5
                },
                summary_width: 0,
                groups:        (1..=5).map(|id| TileDemand { id, rows: 1 }).collect(),
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            match content {
                TileContent::Summary if area.width < TEST_TILE_WIDTH => 30.min(area.height),
                TileContent::Summary => 5.min(area.height),
                TileContent::Group(_) => 1.min(area.height),
                TileContent::Empty(_) => 0,
            }
        }

        fn draw(&self, _: &mut Buffer, _: &TileContent<u32>, _: Rect, _: Color) {}
    }

    type DemandMeasurementWidths = Vec<(TileContent<u32>, u16)>;

    #[derive(Clone, Copy, Default, Eq, PartialEq)]
    enum FramePreparation {
        #[default]
        Unprepared,
        Prepared,
    }

    #[derive(Clone, Copy, Default, Eq, PartialEq)]
    enum TreeHeaders {
        #[default]
        Full,
        Compressed,
    }

    /// A narrow tree omits its heading and requests fewer rows.
    #[derive(Default)]
    struct NarrowTreeDemandCells {
        prepared:           Cell<FramePreparation>,
        compressed_headers: Cell<TreeHeaders>,
        measurements:       RefCell<Vec<DemandMeasurementWidths>>,
    }

    impl crate::TileCells<u32> for NarrowTreeDemandCells {
        fn summary_title(&self) -> &'static str { "accounts" }

        fn prepare_frame(&self, allocations: impl FnOnce() -> Vec<(TileContent<u32>, Rect)>) {
            let allocations = allocations();
            assert!(!allocations.is_empty(), "the grid prepares its allocations");
            self.compressed_headers.set(
                if allocations.iter().any(|(content, area)| {
                    matches!(content, TileContent::Group(_)) && area.width < NARROW_TREE_WIDTH
                }) {
                    TreeHeaders::Compressed
                } else {
                    TreeHeaders::Full
                },
            );
            self.prepared.set(FramePreparation::Prepared);
        }

        fn demands(&self, widths: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            assert!(
                self.prepared.get() == FramePreparation::Prepared,
                "preparation precedes every measurement"
            );
            self.measurements.borrow_mut().push(widths.to_vec());
            TileDemands {
                summary:       if widths.iter().any(|(content, width)| {
                    matches!(content, TileContent::Summary) && *width < NARROW_TREE_WIDTH
                }) {
                    usize::from(NARROW_SUMMARY_ROWS)
                } else {
                    usize::from(WIDE_SUMMARY_ROWS)
                },
                summary_width: SUMMARY_PREFERRED_WIDTH,
                groups:        (1..=6)
                    .map(|id| {
                        let width = widths
                            .iter()
                            .find_map(|(content, width)| {
                                (*content == TileContent::Group(id)).then_some(*width)
                            })
                            .unwrap_or(SUMMARY_PREFERRED_WIDTH);
                        TileDemand {
                            id,
                            rows: if width < NARROW_TREE_WIDTH
                                || self.compressed_headers.get() == TreeHeaders::Compressed
                            {
                                usize::from(COMPRESSED_TREE_ROWS)
                            } else {
                                usize::from(FULL_TREE_ROWS)
                            },
                        }
                    })
                    .collect(),
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            let rows = match content {
                TileContent::Summary if area.width < NARROW_TREE_WIDTH => NARROW_SUMMARY_ROWS,
                TileContent::Summary => WIDE_SUMMARY_ROWS,
                TileContent::Group(_)
                    if area.width < NARROW_TREE_WIDTH
                        || self.compressed_headers.get() == TreeHeaders::Compressed =>
                {
                    COMPRESSED_TREE_ROWS
                },
                TileContent::Group(_) => FULL_TREE_ROWS,
                TileContent::Empty(_) => 0,
            };
            rows.min(area.height)
        }

        fn draw(&self, buffer: &mut Buffer, content: &TileContent<u32>, area: Rect, _: Color) {
            if matches!(content, TileContent::Group(_)) && area.height > 0 {
                let header = if area.width < NARROW_TREE_WIDTH
                    || self.compressed_headers.get() == TreeHeaders::Compressed
                {
                    "session role status"
                } else {
                    "session type role status account"
                };
                buffer.set_string(area.x, area.y, header, ratatui::style::Style::default());
            }
        }
    }

    #[derive(Clone, Copy)]
    enum SummaryLineArrangement {
        Stacked,
        Inline,
    }

    struct ReflowingSummaryCells {
        arrangement: Cell<SummaryLineArrangement>,
    }

    impl ReflowingSummaryCells {
        fn content_rows(&self, content: &TileContent<u32>, width: u16) -> usize {
            match (content, self.arrangement.get()) {
                (TileContent::Summary, SummaryLineArrangement::Stacked)
                    if width < NARROW_TREE_WIDTH =>
                {
                    30
                },
                (TileContent::Summary, _) => 5,
                (TileContent::Group(_), _) => 1,
                (TileContent::Empty(_), _) => 0,
            }
        }
    }

    impl crate::TileCells<u32> for ReflowingSummaryCells {
        fn summary_title(&self) -> &'static str { "accounts" }

        fn demands(&self, widths: &[(TileContent<u32>, u16)]) -> TileDemands<u32> {
            let width = widths
                .iter()
                .find_map(|(content, width)| (*content == TileContent::Summary).then_some(*width))
                .unwrap_or_default();
            TileDemands {
                summary:       self.content_rows(&TileContent::Summary, width),
                summary_width: match self.arrangement.get() {
                    SummaryLineArrangement::Stacked => SUMMARY_PREFERRED_WIDTH,
                    SummaryLineArrangement::Inline => SUMMARY_PREFERRED_WIDTH / 2,
                },
                groups:        (1..=5).map(|id| TileDemand { id, rows: 1 }).collect(),
            }
        }

        fn rows_drawn(&self, content: &TileContent<u32>, area: Rect) -> u16 {
            u16::try_from(self.content_rows(content, area.width))
                .unwrap_or(u16::MAX)
                .min(area.height)
        }

        fn draw(&self, buffer: &mut Buffer, content: &TileContent<u32>, area: Rect, _: Color) {
            for row in 0..crate::TileCells::rows_drawn(self, content, area) {
                buffer.set_string(
                    area.x,
                    area.y + row,
                    "row",
                    ratatui::style::Style::default(),
                );
            }
        }
    }

    /// Assert that no two pieces share more than one border row or column.
    fn assert_no_piece_overlaps(drawing: &TileDrawing<u32>, raw: u32) {
        let clips: Vec<_> = drawing
            .placements()
            .map(|piece| (piece.content.clone(), piece.frame.clip()))
            .collect();
        for (index, (content, clip)) in clips.iter().enumerate() {
            for (other, other_clip) in &clips[index + 1..] {
                let overlap = clip.intersection(*other_clip);
                assert!(
                    overlap.height <= 1 || overlap.width <= 1,
                    "{raw}: {content:?} {clip:?} overlaps {other:?} {other_clip:?}"
                );
            }
        }
    }

    fn draw_view_frame(
        grid: &mut TileGrid<u32>,
        cells: &impl crate::TileCells<u32>,
        area: Rect,
        growth: TileGrowth,
    ) {
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        crate::draw_tile_grid(
            &mut buffer,
            grid,
            area,
            growth,
            TileGridContents::Shown,
            cells,
            ColorMode::Colored,
        );
    }

    /// A scan of `groups` quiet cells whose summary asks for `width`
    /// columns across.
    fn wide_summary(groups: &[u32], width: u16) -> TileDemands<u32> {
        TileDemands {
            summary_width: width,
            ..quiet(groups)
        }
    }

    /// Render the new widths, then inspect the one motion the key started.
    fn assert_width_changing_key_moves_once(
        grid: &mut TileGrid<u32>,
        cells: &WidthDependentSummaryCells,
        area: Rect,
        growth: TileGrowth,
        action: TileAction,
        expected_depth: usize,
    ) {
        grid.apply(action, growth);
        assert!(matches!(grid.motion, GridMotion::Moving(_)));
        draw_view_frame(grid, cells, area, growth);
        assert!(grid.pending.is_empty(), "the key has no second motion");
        assert_eq!(grid.depth, expected_depth);

        let contents = [TileContent::Summary, TileContent::Group(1)];
        let mut paths = vec![Vec::new(); contents.len()];
        for raw in grid.distinct_motion_steps_for_test(area, growth) {
            grid.measure_row_steps(
                area,
                growth,
                raw,
                |content, area| crate::TileCells::rows_drawn(cells, content, area),
                |content, area| crate::TileCells::rows_kept(cells, content, area),
            );
            let drawing = grid.drawing_at(area, growth, raw);
            for (content, path) in contents.iter().zip(&mut paths) {
                let height = drawing
                    .placements()
                    .find(|placement| &placement.content == content)
                    .map(|placement| placement.frame.clip().height)
                    .expect("the unchanged cell remains visible");
                path.push(height);
            }
        }
        for (content, heights) in contents.iter().zip(paths) {
            let (&start, &end) = heights
                .first()
                .zip(heights.last())
                .expect("the key draws one motion");
            let one_way = if start <= end {
                heights.windows(2).all(|pair| pair[0] <= pair[1])
            } else {
                heights.windows(2).all(|pair| pair[0] >= pair[1])
            };
            assert!(one_way, "{content:?} reverses through {heights:?}");
        }

        grid.advance();
        assert!(matches!(grid.motion, GridMotion::Settled));
        assert_eq!(grid.depth, expected_depth);
        draw_view_frame(grid, cells, area, growth);
    }

    /// Every placement assigned to a band shares both outside rows and
    /// every divider between them with the piece beside it.
    fn assert_shared_piece_rows(grid: &TileGrid<u32>, growth: TileGrowth) {
        for raw in motion_steps() {
            let drawing = grid.drawing_at(test_area(), growth, raw);
            for &band in &drawing.column_bands {
                let pieces: Vec<Rect> = drawing
                    .placements()
                    .map(|placement| placement.frame.clip())
                    .filter(|rect| rect.x == band.x && rect.width == band.width)
                    .collect();
                assert!(!pieces.is_empty(), "column {band:?} has no pieces at {raw}");
                assert_eq!(
                    pieces[0].top(),
                    band.top(),
                    "first boundary at {raw}: {band:?}, {pieces:?}"
                );
                assert_eq!(
                    pieces.last().map(|piece| piece.bottom()),
                    Some(band.bottom())
                );
                for pair in pieces.windows(2) {
                    assert_eq!(
                        pair[0].bottom() - 1,
                        pair[1].top(),
                        "shared boundary at {raw}: {band:?}, {pieces:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_growth_change_during_demand_motion_keeps_every_group_visible() {
        let (mut grid, area, _, demands) = demand_resize_motion_fixture();
        let growth = redistribute(1);
        grid.sync(&demands, growth);
        grid.set_layout(area, growth);
        assert_growth_keeps_groups_visible(&grid, area, growth);
    }

    #[test]
    fn a_layout_growth_change_replans_the_motion_endpoints() {
        let (mut grid, area, _, _) = demand_resize_motion_fixture();
        let growth = redistribute(1);
        grid.set_layout(area, growth);
        assert_growth_keeps_groups_visible(&grid, area, growth);
    }

    #[test]
    fn a_floor_change_rechecks_the_painted_widened_summary_endpoint() {
        let (mut grid, area, growth, demands) = painted_widened_floor_fixture();
        grid.set_min_tile_height(6);
        grid.sync(&demands, growth);
        grid.measure_row_steps(
            area,
            growth,
            PROGRESS_SCALE / 2,
            |_, content| content.height,
            |_, content| content.height,
        );
        let drawing = grid.drawing_at(area, growth, PROGRESS_SCALE / 2);
        assert_ne!(drawing.pieces, [] as [TilePiece<u32>; 0]);
        for piece in &drawing.pieces {
            assert!(piece.placement.frame.clip().height >= 6);
        }
    }

    #[test]
    fn a_floor_change_discards_queued_endpoints_and_measured_motion_heights() {
        assert_layout_change_discards_old_motion_geometry(MotionLayoutChange::HeightFloor);
    }

    #[test]
    fn width_limited_admission_keeps_resident_motion_within_the_band_budget() {
        let area = Rect::new(0, 0, 80, 47);
        let growth = TileGrowth {
            initial_rows:  4,
            fill:          TileFill::Redistribute,
            widen_summary: false,
        };
        let mut grid = TileGrid::<u32>::new();
        grid.set_min_tile_width(40);
        grid.set_min_tile_height(6);
        grid.set_layout(area, growth);
        let mut demands = TileDemands {
            summary:       0,
            summary_width: 0,
            groups:        (1..=19).map(|id| TileDemand { id, rows: 1 }).collect(),
        };
        grid.sync(&demands, growth);
        grid.settle_for_test();
        demands.groups[0].rows = 12;
        grid.sync(&demands, growth);
        let progress = PROGRESS_SCALE / 2;
        grid.measure_row_steps(
            area,
            growth,
            progress,
            |_, content| content.height,
            |_, content| content.height,
        );
        let drawing = grid.drawing_at_with_height_snap(area, growth, progress, &HeightSnap::Off);
        assert_ne!(drawing.pieces, [] as [TilePiece<u32>; 0]);
        for piece in &drawing.pieces {
            let frame = piece.placement.frame.clip();
            assert!(
                frame.height >= 6,
                "a resident must keep its framed floor: {frame:?}"
            );
            assert!(
                frame.top() >= area.top() && frame.bottom() <= area.bottom(),
                "a resident must stay within its band: {frame:?}"
            );
        }
        assert!(
            grid.slots.len() + TABLE_CELL <= 18,
            "two 47-row columns admit at most nine six-row residents each"
        );
        assert_eq!(grid.demands.groups.len(), 19);
    }

    #[test]
    fn no_resident_piece_is_under_the_floor_in_flight() {
        let floor = MIN_TILE_HEIGHT.saturating_mul(2);
        let growth = add_new(4);
        let area = Rect::new(0, 0, TEST_WIDTH, shared_run(4, floor));
        let moving = |from: Vec<Slot<u32>>, to: Vec<Slot<u32>>| {
            let mut grid = TileGrid::new();
            grid.set_min_tile_height(floor);
            grid.set_layout(area, growth);
            grid.held = even(from.len() + TABLE_CELL);
            grid.slots = from;
            grid.queue(vec![to]);
            grid
        };
        let opening = moving(
            vec![Slot::Group(1), Slot::Group(2)],
            vec![Slot::Group(1), Slot::Group(99), Slot::Group(2)],
        );
        let closing = moving(
            vec![Slot::Group(1), Slot::Group(99), Slot::Group(2)],
            vec![Slot::Group(1), Slot::Group(2)],
        );

        for (label, grid) in [("opening", opening), ("closing", closing)] {
            for raw in motion_steps() {
                let drawing = grid.drawing_at(area, growth, raw);
                for resident in [
                    TileContent::Summary,
                    TileContent::Group(1),
                    TileContent::Group(2),
                ] {
                    let pieces = drawing
                        .pieces
                        .iter()
                        .filter(|piece| piece.placement.content == resident)
                        .collect::<Vec<_>>();
                    assert_eq!(
                        pieces.len(),
                        1,
                        "{label} at {raw} draws one resident {resident:?}"
                    );
                    let rect = pieces[0].placement.frame.clip();
                    assert!(
                        rect.height >= floor,
                        "{label} at {raw} draws {resident:?} under the floor: {rect:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_shrinking_summary_that_widens_keeps_resident_pieces_at_the_floor() {
        let floor = 6;
        let area = Rect::new(0, 0, 80, 21);
        let growth = widening(3);
        let slots = vec![
            Slot::Group(1),
            Slot::Group(2),
            Slot::Group(3),
            Slot::Group(4),
        ];
        let before = HeldCellLayout {
            rows:          row_demands(&[11, 6, 6, 6, 6]),
            focused:       FocusLocation::Departing,
            summary_span:  1,
            summary_depth: 1,
        };
        let mut grid = TileGrid::new();
        grid.set_min_tile_height(floor);
        grid.set_layout(area, growth);
        grid.slots = slots.clone();
        grid.held = HeldCellLayout {
            rows:          row_demands(&[6, 6, 10, 6, 6]),
            focused:       FocusLocation::Departing,
            summary_span:  2,
            summary_depth: 1,
        };
        let source = Grid::new(area, &before, growth, &grid.settings);
        grid.motion = GridMotion::Moving(Transition {
            from:         slots,
            held:         before,
            source:       Box::new(source),
            started:      Instant::now(),
            millis:       1,
            depth_status: DestinationDepthStatus::Resolved,
        });

        for raw in motion_steps().chain([PROGRESS_SCALE / 2]) {
            let drawing = grid.drawing_at(area, growth, raw);
            for piece in &drawing.pieces {
                assert!(
                    piece.placement.frame.clip().height >= floor,
                    "at {raw}, {:?} is under the floor: {:?}",
                    piece.placement.content,
                    piece.placement.frame.clip()
                );
            }
        }
    }

    /// A summary that changes height as it widens or narrows changes it
    /// while it covers only the columns it keeps, so its border never runs
    /// through the top cell of a column it widens over or draws back from.
    #[test]
    fn a_summary_changing_height_and_span_never_covers_a_cell() {
        let area = Rect::new(0, 0, 80, 21);
        let growth = widening(3);
        let slots = vec![
            Slot::Group(1),
            Slot::Group(2),
            Slot::Group(3),
            Slot::Group(4),
        ];
        let narrow = HeldCellLayout {
            rows:          row_demands(&[11, 6, 6, 6, 6]),
            focused:       FocusLocation::Departing,
            summary_span:  1,
            summary_depth: 1,
        };
        let wide = HeldCellLayout {
            rows: row_demands(&[6, 6, 10, 6, 6]),
            summary_span: 2,
            ..narrow
        };
        for (before, after) in [(narrow.clone(), wide.clone()), (wide, narrow)] {
            let mut grid = TileGrid::new();
            grid.set_layout(area, growth);
            grid.slots = slots.clone();
            grid.held = after;
            let source = Grid::new(area, &before, growth, &grid.settings);
            grid.motion = GridMotion::Moving(Transition {
                from:         slots.clone(),
                held:         before,
                source:       Box::new(source),
                started:      Instant::now(),
                millis:       1,
                depth_status: DestinationDepthStatus::Resolved,
            });
            for raw in motion_steps().chain([PROGRESS_SCALE / 2]) {
                assert_no_piece_overlaps(&grid.drawing_at(area, growth, raw), raw);
            }
        }
    }

    #[test]
    fn holds_in_counts_the_headed_summary_depth() {
        let growth = redistribute(1);
        let mut grid = TileGrid::<u32>::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        grid.slots = vec![Slot::Empty(0), Slot::Empty(1), Slot::Empty(2)];
        grid.depth = 2;
        // Two columns hold two floor-height cells each, but not the extra summary position.
        let area = Rect::new(0, 0, 80, 5);

        assert!(fits(area, grid.count(), growth, &grid.settings));
        assert!(!grid.holds_in(area, growth));
    }

    #[test]
    fn falling_tree_demand_keeps_the_first_selected_destination() {
        let area = Rect::new(0, 0, 80, 70);
        let growth = TileGrowth {
            widen_summary: true,
            ..redistribute(8)
        };
        let mut grid = TileGrid::<u32>::new();
        grid.set_min_tile_width(33);
        grid.set_summary_row_allocation(SummaryRowAllocation::BeforeTiles);
        grid.set_tile_width_floor(TileWidthFloor::CompressSingleColumn);
        let cells = NarrowTreeDemandCells::default();
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        let destination = grid.placements(area, growth);
        cells.prepared.set(FramePreparation::Unprepared);
        cells.measurements.borrow_mut().clear();
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        assert_eq!(
            grid.placements(area, growth),
            destination,
            "the second draw keeps the selected destination"
        );
        cells.measurements.borrow_mut().clear();
        draw_view_frame(&mut grid, &cells, area, growth);
        assert_eq!(
            cells.measurements.borrow().len(),
            1,
            "an unchanged draw measures only the drawn display"
        );
    }

    #[test]
    fn narrow_candidate_row_changes_reselect_a_wide_summary() {
        let area = Rect::new(0, 0, 80, 35);
        let growth = TileGrowth {
            widen_summary: true,
            ..redistribute(4)
        };
        let mut grid = TileGrid::<u32>::new();
        grid.set_min_tile_width(33);
        grid.set_summary_row_allocation(SummaryRowAllocation::BeforeTiles);
        let cells = ReflowingSummaryCells {
            arrangement: Cell::new(SummaryLineArrangement::Stacked),
        };
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        draw_view_frame(&mut grid, &cells, area, growth);
        let before = grid.placements(area, growth);
        let columns = before
            .iter()
            .filter(|piece| matches!(piece.content, TileContent::Group(_)))
            .map(|piece| piece.frame.rect().x)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            columns.len(),
            2,
            "the draw must probe a narrow two-column candidate"
        );
        let wide = [(TileContent::Summary, SUMMARY_PREFERRED_WIDTH)];
        let before_rows = crate::TileCells::demands(&cells, &wide).summary;
        cells.arrangement.set(SummaryLineArrangement::Inline);
        assert_eq!(
            crate::TileCells::demands(&cells, &wide).summary,
            before_rows,
            "the current wide summary requests the same rows"
        );
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        draw_view_frame(&mut grid, &cells, area, growth);
        let after = grid.placements(area, growth);
        let summary_width = |placements: &[TilePlacement<u32>]| {
            placements
                .iter()
                .find(|piece| piece.content == TileContent::Summary)
                .expect("the summary remains visible")
                .frame
                .inner()
                .width
        };
        assert!(
            summary_width(&after) < summary_width(&before),
            "the narrow candidate now fits and must replace the wide allocation: before={before:?}, after={after:?}"
        );
    }

    #[test]
    fn the_cells_view_keeps_cells_while_the_summary_draws_fewer_rows_beside_them() {
        let area = Rect::new(0, 0, TEST_TILE_WIDTH.saturating_mul(2), 20);
        let growth = TileGrowth::default();
        let cells = SameFrameSummaryCells { alone_rows: 8 };
        let mut grid = TileGrid::<u32>::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        draw_view_frame(&mut grid, &cells, area, growth);

        assert_eq!(grid.display(), GridDisplay::Cells);
    }

    #[test]
    fn the_cells_view_returns_while_the_summary_is_cut_beside_them() {
        let area = Rect::new(0, 0, TEST_WIDTH, 18);
        let growth = TileGrowth::default();
        let cells = ViewProbeCells {
            summary_demand: 11,
            summary_drawn:  6,
            group_demand:   11,
            group_drawn:    6,
        };
        let mut grid = TileGrid::<u32>::new();
        grid.set_view(TileView::Summary);
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        draw_view_frame(&mut grid, &cells, area, growth);
        assert_eq!(grid.display(), GridDisplay::SummaryAlone);

        grid.set_view(TileView::Cells);
        draw_view_frame(&mut grid, &cells, area, growth);

        assert_eq!(grid.display(), GridDisplay::Cells);
    }

    /// A new column narrows every column while the summary widens over the
    /// next one, and a closing column does the reverse. The dividers move on
    /// the step's clock while the summary takes its own turn, so its far edge
    /// follows the moving divider, and no frame draws a cell over the summary.
    #[test]
    fn a_summary_changing_span_as_a_column_opens_or_closes_never_covers_a_cell() {
        let area = Rect::new(0, 0, 120, TEST_HEIGHT);
        let growth = widening(3);
        let summary_width = 50;
        let two_columns: &[u32] = &[1, 2, 3, 4, 5];
        let three_columns: &[u32] = &[1, 2, 3, 4, 5, 6];
        for (from, to, span) in [
            (two_columns, three_columns, 2),
            (three_columns, two_columns, 1),
        ] {
            let mut grid = TileGrid::new();
            grid.set_layout(area, growth);
            grid.sync(&wide_summary(from, summary_width), growth);
            grid.settle_for_test();
            assert_ne!(grid.held.summary_span, span);
            grid.sync(&wide_summary(to, summary_width), growth);
            for raw in motion_steps() {
                assert_no_piece_overlaps(&grid.drawing_at(area, growth, raw), raw);
            }
            grid.settle_for_test();
            assert_eq!(grid.held.summary_span, span);
        }
    }

    /// The grid widens the summary only while the setting is on.
    #[test]
    fn the_summary_widens_only_when_the_setting_is_on() {
        for (growth, span) in [(redistribute(3), 1), (widening(3), 2)] {
            let mut grid = TileGrid::new();
            grid.set_layout(test_area(), growth);
            grid.sync(&wide_summary(&[1, 2, 3], u16::MAX), growth);
            grid.settle_for_test();
            assert_eq!(grid.held.summary_span, span, "{growth:?}");
            let width = grid.content_widths(test_area(), growth)[0].1;
            let expected = if span == 1 {
                TEST_WIDTH / 2 - 1
            } else {
                TEST_WIDTH - 2
            };
            assert_eq!(width, expected, "{growth:?}");
        }
    }

    /// Up from the top of a column the summary covers reaches the
    /// summary, and a sideways step from it passes over what it covers.
    #[test]
    fn the_arrows_treat_a_widened_summary_as_heading_what_it_covers() {
        let growth = widening(3);
        let mut grid = TileGrid::new();
        grid.set_layout(test_area(), growth);
        grid.sync(&wide_summary(&[1, 2, 3], u16::MAX), growth);
        grid.settle_for_test();
        grid.focus_cell(TABLE_CELL + 2);
        grid.apply(TileAction::FocusUp, growth);
        assert_eq!(grid.focus, Focus::Summary);
        grid.apply(TileAction::FocusRight, growth);
        assert_eq!(grid.focus, Focus::Summary, "nothing stands right of it");
        grid.apply(TileAction::FocusDown, growth);
        assert_eq!(grid.focus, Focus::Cell(Slot::Group(1)));
        grid.focus_cell(TABLE_CELL + 3);
        grid.apply(TileAction::FocusLeft, growth);
        assert_eq!(grid.focus, Focus::Cell(Slot::Group(1)));
    }

    #[test]
    fn an_exact_demand_change_redivides_without_motion() {
        let growth = add_new(3);
        let demands = |small| TileDemands {
            summary:       small,
            summary_width: 0,
            groups:        vec![
                TileDemand { id: 1, rows: 100 },
                TileDemand { id: 2, rows: 12 },
            ],
        };
        let mut grid = TileGrid::new();
        grid.set_layout(test_area(), growth);
        grid.sync(&demands(1), growth);
        grid.settle_for_test();
        let before = Grid::new(test_area(), &grid.held, growth, &grid.settings)
            .cell(TABLE_CELL)
            .expect("the summary is placed")
            .height;

        grid.sync(&demands(2), growth);

        assert!(matches!(grid.motion, GridMotion::Settled));
        let after = Grid::new(test_area(), &grid.held, growth, &grid.settings)
            .cell(TABLE_CELL)
            .expect("the summary is placed")
            .height;
        assert_eq!((before, after), (3, 4));
    }

    #[test]
    fn a_shrinking_cell_updates_its_exact_demand_across_a_step_boundary() {
        let growth = add_new(3);
        let demands = |last| TileDemands {
            summary:       1,
            summary_width: 0,
            groups:        vec![
                TileDemand { id: 1, rows: 100 },
                TileDemand {
                    id:   2,
                    rows: last,
                },
            ],
        };
        let mut grid = TileGrid::new();
        grid.set_layout(test_area(), growth);
        grid.sync(&demands(4), growth);
        grid.settle_for_test();
        let heights = |grid: &TileGrid<u32>| {
            let resolved = Grid::new(test_area(), &grid.held, growth, &grid.settings);
            (TABLE_CELL..=TABLE_CELL + 2)
                .map(|cell| {
                    resolved
                        .cell(cell)
                        .expect("the column holds the cell")
                        .height
                })
                .collect::<Vec<_>>()
        };

        assert_eq!(heights(&grid), vec![3, 33, 6]);
        grid.sync(&demands(3), growth);
        grid.settle_for_test();

        assert_eq!(heights(&grid), vec![3, 34, 5]);
        assert_eq!(
            grid.held.rows[2].stepped_framed(),
            demanded_rows(4),
            "the held layout retains the earlier step"
        );
        assert_eq!(
            grid.held.rows[2].exact_framed(),
            TileSettings::default().demanded_rows(3).exact_framed(),
            "the held layout accepts the current exact demand"
        );
    }

    /// A scan that moves no cell but changes what one is asking for
    /// still travels: the column re-divides over the animation rather
    /// than snapping to the new split.
    #[test]
    fn a_column_re_dividing_travels_the_way_a_cell_moving_does() {
        let mut grid = seeded_grid();
        grid.sync(&quiet(&[7]), redistribute(4));
        grid.settle_for_test();
        assert!(
            matches!(grid.motion, GridMotion::Settled),
            "the arrangement has settled"
        );

        grid.sync(&busy(&[(7, usize::from(TEST_HEIGHT))]), redistribute(4));

        let transition = match &grid.motion {
            GridMotion::Moving(transition) => Some(transition),
            GridMotion::Settled => None,
        }
        .expect("the new demand starts a transition");
        assert_eq!(
            transition.from, grid.slots,
            "no cell moved -- the same slots stand at the same numbers"
        );
        assert_ne!(
            transition.held, grid.held,
            "but the column is divided differently at either end of it"
        );
    }

    #[test]
    fn placements_are_the_summary_alone_while_the_cells_are_hidden() {
        let growth = redistribute(4);
        let wide_area = Rect::new(0, 0, 200, TEST_HEIGHT);
        // No core-width tile fits, so only the summary can be placed.
        let narrow_area = Rect::new(0, 0, TEST_TILE_WIDTH - 1, TEST_HEIGHT);
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        grid.set_layout(wide_area, growth);
        grid.sync(&quiet(&[1, 2, 3, 4, 5, 6]), growth);
        grid.settle_for_test();
        assert_eq!(grid.drawing(wide_area, growth).column_bands.len(), 3);
        assert_eq!(grid.drawing(narrow_area, growth).column_bands, Vec::new());

        let placements = grid.placements(narrow_area, growth);
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].content, TileContent::Summary);
        assert_eq!(placements[0].frame.rect(), narrow_area);
        assert_eq!(placements[0].frame.clip(), narrow_area);
        assert!(placements[0].frame.is_focused());
    }

    /// Cell 5 leaves the top of column two and arrives at the bottom of
    /// column one, so mid-transition it is drawn twice -- once in each.
    #[test]
    fn a_cell_changing_column_is_drawn_in_both() {
        let area = test_area();
        let growth = redistribute(4);
        let before = (1..=15).collect::<Vec<_>>();
        let after = (1..=16).collect::<Vec<_>>();
        let grid = synced_motion(&before, &after, growth);
        let drawing = grid.drawing_at(area, growth, PROGRESS_SCALE / 2);
        let pieces = drawing
            .placements()
            .filter(|placement| placement.content == TileContent::Group(4))
            .collect::<Vec<_>>();
        assert_eq!(pieces.len(), 2);
        let leaving = pieces
            .iter()
            .find(|placement| placement.frame.shift() < 0)
            .expect("the piece leaving travels upward");
        let arriving = pieces
            .iter()
            .find(|placement| placement.frame.shift() > 0)
            .expect("the piece arriving is still below");
        assert_eq!(
            (leaving.frame.clip().x, leaving.frame.clip().width),
            (drawing.column_bands[1].x, drawing.column_bands[1].width),
            "the leaving piece stays in its old column"
        );
        assert_eq!(
            (arriving.frame.clip().x, arriving.frame.clip().width),
            (drawing.column_bands[0].x, drawing.column_bands[0].width),
            "the arriving piece stands in its new column"
        );
        assert_eq!(
            i32::from(leaving.frame.rect().bottom()) + leaving.frame.shift(),
            i32::from(leaving.frame.clip().bottom()),
            "the leaving contents share the top-edge divider"
        );
        assert_eq!(
            i32::from(arriving.frame.rect().top()) + arriving.frame.shift(),
            i32::from(arriving.frame.clip().top()),
            "the arriving contents share the bottom-edge divider"
        );
    }

    #[test]
    fn every_queued_state_keeps_surviving_cells_in_an_endpoint_column() {
        let growth = redistribute(2);
        let area = Rect {
            height: TEST_HEIGHT.saturating_add(1),
            ..test_area()
        };
        for (before, after, start_depth, final_depth) in [
            (&[1, 2][..], &[1, 99, 2][..], 2, 3),
            (&[1, 99, 2][..], &[1, 2][..], 3, 2),
        ] {
            let demands = |ids: &[u32]| TileDemands {
                summary:       37,
                summary_width: 0,
                groups:        ids.iter().map(|&id| TileDemand { id, rows: 0 }).collect(),
            };
            let mut grid = seeded_grid();
            grid.set_layout(area, growth);
            grid.sync(&demands(before), growth);
            grid.settle_for_test();
            assert_eq!(grid.depth, start_depth);
            let start = grid.slots.clone();

            grid.sync(&demands(after), growth);
            let finish = grid.target();
            assert_eq!(grid.target_depth(), final_depth);
            assert_eq!(
                finish,
                after.iter().copied().map(Slot::Group).collect::<Vec<_>>()
            );
            for (slots, depth) in std::iter::once((&grid.slots, grid.depth))
                .chain(grid.pending.iter().map(|step| (&step.slots, step.depth)))
            {
                assert!(
                    queued_cells_keep_endpoint_columns(
                        &QueuedArrangement {
                            slots:         &start,
                            summary_depth: start_depth,
                        },
                        &QueuedArrangement {
                            slots:         &finish,
                            summary_depth: final_depth,
                        },
                        &QueuedArrangement {
                            slots,
                            summary_depth: depth
                        },
                        growth,
                        area,
                        &grid.settings,
                    ),
                    "{before:?}@{start_depth} -> {after:?}@{final_depth} queued {slots:?}@{depth}"
                );
            }
        }
    }

    #[test]
    fn adding_the_tenth_live_cell_never_draws_a_survivor_in_a_third_column() {
        let area = Rect::new(0, 0, 200, 50);
        let growth = TileGrowth::default();
        let demands = TileDemands {
            summary:       13,
            summary_width: 0,
            groups:        (1..=8).map(|id| TileDemand { id, rows: 13 }).collect(),
        };
        let mut grid = TileGrid::new();
        grid.set_layout(area, growth);
        grid.sync(&demands, growth);
        grid.settle_for_test();
        assert_eq!(grid.count(), 9);
        assert_eq!(grid.depth, 1);

        grid.apply(TileAction::Add, growth);
        assert_eq!(grid.target().len() + TABLE_CELL, 10);
        assert_eq!(grid.target_depth(), 1);

        let mut steps = 0;
        while let GridMotion::Moving(transition) = &grid.motion {
            steps += 1;
            let before = Grid::new(area, &transition.held, growth, &grid.settings);
            let after_held = grid.drawn_held();
            let after = Grid::new(area, &after_held, growth, &grid.settings);
            let survivors = transition
                .from
                .iter()
                .filter(|slot| grid.slots.contains(slot))
                .filter_map(|slot| match slot {
                    Slot::Group(id) => Some((*id, slot)),
                    Slot::Empty(_) => None,
                })
                .collect::<Vec<_>>();
            for raw in motion_steps() {
                let drawing = grid.drawing_at(area, growth, raw);
                for &(id, slot) in &survivors {
                    let Some(before_cell) = cell_of(&transition.from, slot) else {
                        continue;
                    };
                    let Some(after_cell) = cell_of(&grid.slots, slot) else {
                        continue;
                    };
                    let endpoint_columns =
                        [before.column_of(before_cell), after.column_of(after_cell)];
                    for placement in drawing
                        .placements()
                        .filter(|placement| placement.content == TileContent::Group(id))
                    {
                        let clip = placement.frame.clip();
                        assert!(
                            endpoint_columns.into_iter().flatten().any(|column| {
                                drawing.column_bands.get(column).is_some_and(|band| {
                                    clip.x == band.x && clip.width == band.width
                                })
                            }),
                            "step {steps} at raw {raw} draws {id} in {clip:?}, outside endpoint columns {endpoint_columns:?}"
                        );
                    }
                }
            }
            grid.advance();
        }
        assert!(steps > 0, "adding the tenth cell queues motion");
    }

    #[test]
    fn a_key_that_changes_slots_and_depth_queues_one_step() {
        let (mut grid, _, growth) = depth_changing_key_grid();
        for (action, final_depth) in [(TileAction::Add, 1), (TileAction::Remove, 2)] {
            assert!(matches!(grid.motion, GridMotion::Settled));
            grid.apply(action, growth);
            assert!(matches!(grid.motion, GridMotion::Moving(_)));
            assert_eq!(grid.depth, final_depth);
            assert!(grid.pending.is_empty());
            grid.advance();
        }
    }

    #[test]
    fn a_key_whose_new_widths_change_demands_still_moves_once() {
        let area = Rect::new(0, 0, TEST_TILE_WIDTH.saturating_mul(3), TEST_HEIGHT);
        let growth = TileGrowth::default();
        let cells = WidthDependentSummaryCells;
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        grid.set_min_tile_height(6);
        draw_view_frame(&mut grid, &cells, area, growth);
        grid.settle_for_test();
        draw_view_frame(&mut grid, &cells, area, growth);
        assert_eq!(grid.count(), 6);
        assert_eq!(grid.depth, 1);

        assert_width_changing_key_moves_once(&mut grid, &cells, area, growth, TileAction::Add, 2);
        assert_width_changing_key_moves_once(
            &mut grid,
            &cells,
            area,
            growth,
            TileAction::Remove,
            1,
        );
    }

    #[test]
    fn a_previous_empty_height_below_the_destination_floor_keeps_ordered_bounds() {
        let (mut grid, area, growth) =
            exact_slot_height_motion(&[9, 3], &[6, 6], vec![Slot::Empty(0)], vec![Slot::Empty(0)]);
        let previous = grid.drawing_at_with_height_snap(area, growth, 0, &HeightSnap::Off);
        let heights = previous
            .placements()
            .map(|placement| placement.frame.clip().height)
            .collect::<Vec<_>>();
        assert_eq!(heights, [9, 3]);
        grid.motion_heights = MotionHeightPath {
            area,
            growth,
            progress: 0,
            piece_heights: heights,
        };
        grid.set_min_tile_height(6);
        grid.demands = TileDemands {
            summary:       100,
            summary_width: 0,
            groups:        Vec::new(),
        };

        grid.measure_row_steps(
            area,
            growth,
            1,
            |content, area| match content {
                TileContent::Empty(_) => 0,
                _ => area.height,
            },
            |content, area| match content {
                TileContent::Empty(_) => 0,
                _ => area.height,
            },
        );

        let destination = grid.resolved_grid(area, &grid.drawn_held(), growth);
        assert_eq!(destination.rules.min_tile_height.get(), 6);
        assert_eq!(destination.resolved.panes.len(), 2);
        for pane in &destination.resolved.panes {
            assert!(
                (destination.rules.min_tile_height.get()..=area.height).contains(&pane.area.height)
            );
        }
        assert_eq!(destination.resolved.panes[1].area.height, 6);
    }

    #[test]
    fn a_departure_uses_recorded_heights_when_its_rows_drop_to_zero() {
        let area = test_area();
        let growth = redistribute(4);
        let mut grid = TileGrid::new();
        grid.set_view(TileView::Cells);
        grid.set_layout(area, growth);
        grid.sync(&tall_demands(&[1, 2, 3]), growth);
        grid.settle_for_test();
        let recorded = recorded_settled_heights(&mut grid, area, growth);
        grid.sync(&tall_demands(&[1, 3]), growth);

        let remaining = [
            TileContent::Summary,
            TileContent::Group(1),
            TileContent::Group(3),
        ];
        let mut paths = vec![Vec::new(); remaining.len()];
        for raw in motion_steps() {
            grid.measure_row_steps(
                area,
                growth,
                raw,
                |content, area| match content {
                    TileContent::Group(2) | TileContent::Empty(_) => 0,
                    TileContent::Summary | TileContent::Group(_) => area.height,
                },
                |content, area| match content {
                    TileContent::Group(2) | TileContent::Empty(_) => 0,
                    TileContent::Summary | TileContent::Group(_) => area.height,
                },
            );
            let drawing = grid.drawing_at(area, growth, raw);
            if raw == 0 {
                for (content, height) in &recorded {
                    assert_eq!(piece_height(&drawing, content), Some(*height));
                }
            }
            for (content, heights) in remaining.iter().zip(&mut paths) {
                heights.push(
                    piece_height(&drawing, content)
                        .expect("each remaining piece stays in the drawing"),
                );
            }
        }

        for (content, heights) in remaining.iter().zip(paths) {
            let start = recorded
                .iter()
                .find_map(|(recorded, height)| (recorded == content).then_some(*height))
                .expect("the settled frame contains every remaining piece");
            let end = heights.last().copied().unwrap_or(start);
            let one_way = if start <= end {
                heights.iter().all(|height| *height >= start)
                    && heights.windows(2).all(|pair| pair[0] <= pair[1])
            } else {
                heights.iter().all(|height| *height <= start)
                    && heights.windows(2).all(|pair| pair[0] >= pair[1])
            };
            assert!(
                one_way,
                "{content:?} reverses from {start} through {heights:?}"
            );
        }
    }

    #[test]
    fn a_resize_during_motion_draws_every_column_inside_the_new_area() {
        let old_area = Rect::new(0, 0, 80, 30);
        let new_area = Rect::new(10, 5, 60, 22);
        let growth = redistribute(1);
        let slots = (1..=3).map(Slot::Group).collect::<Vec<_>>();
        let source_held = HeldCellLayout {
            rows:          row_demands(&[8, 8, 8, 8]),
            focused:       FocusLocation::Departing,
            summary_span:  1,
            summary_depth: 1,
        };
        let destination_held = HeldCellLayout {
            rows: row_demands(&[10, 6, 10, 6]),
            ..source_held
        };
        let source = Grid::new(old_area, &source_held, growth, &TileSettings::default());
        let mut grid = TileGrid::new();
        grid.set_view(TileView::Cells);
        grid.set_layout(old_area, growth);
        grid.slots = slots.clone();
        grid.held = destination_held;
        grid.motion = GridMotion::Moving(Transition {
            from:         slots,
            held:         source_held,
            source:       Box::new(source),
            started:      Instant::now(),
            millis:       1,
            depth_status: DestinationDepthStatus::Resolved,
        });
        let _ = filled_height_drawing(
            &mut grid,
            old_area,
            growth,
            PROGRESS_SCALE.saturating_div(4),
        );

        grid.set_layout(new_area, growth);
        for raw in PROGRESS_SCALE.saturating_div(4)..=PROGRESS_SCALE {
            let drawing = filled_height_drawing(&mut grid, new_area, growth, raw);

            assert_eq!(drawing.column_bands.len(), 2);
            for band in &drawing.column_bands {
                assert_eq!(
                    (band.top(), band.bottom()),
                    (new_area.top(), new_area.bottom()),
                    "column outer rows at {raw}"
                );
                assert!(band.left() >= new_area.left(), "column left at {raw}");
                assert!(band.right() <= new_area.right(), "column right at {raw}");
            }
            for placement in drawing.placements() {
                let clip = placement.frame.clip();
                assert!(clip.left() >= new_area.left(), "piece left at {raw}");
                assert!(clip.right() <= new_area.right(), "piece right at {raw}");
                assert!(clip.top() >= new_area.top(), "piece top at {raw}");
                assert!(clip.bottom() <= new_area.bottom(), "piece bottom at {raw}");
            }
        }
    }

    #[test]
    fn a_whole_moving_piece_gives_spare_rows_to_a_cutting_mate() {
        let compact_height = MIN_TILE_HEIGHT.saturating_mul(2);
        let expanded_height = compact_height.saturating_add(4);
        let (grid, area, growth) = exact_height_motion(
            &[compact_height, expanded_height],
            &[expanded_height, compact_height],
        );
        let whole_rows = draw::content_area(frame_inner(Rect {
            height: compact_height,
            ..area
        }))
        .height;

        for raw in 1..PROGRESS_SCALE {
            let unsnapped = grid.drawing_at_with_height_snap(area, growth, raw, &HeightSnap::Off);
            let mut row_usage = Vec::new();
            for piece in &unsnapped.pieces {
                for height in compact_height..=expanded_height {
                    let content_area = draw::content_area(frame_inner(Rect {
                        height,
                        ..piece.placement.frame.clip()
                    }));
                    measure_frame_row_use(
                        &mut row_usage,
                        &piece.placement.content,
                        content_area,
                        &mut |content, area| match content {
                            TileContent::Summary => whole_rows.min(area.height),
                            TileContent::Group(_) | TileContent::Empty(_) => area.height,
                        },
                        &mut |content, area| match content {
                            TileContent::Summary => whole_rows.min(area.height),
                            TileContent::Group(_) | TileContent::Empty(_) => area.height,
                        },
                    );
                }
            }
            let height_snap = HeightSnap::Frame {
                row_usage: &row_usage,
                path:      PieceHeightPath::AdvanceFrom(&[]),
            };
            let drawing = grid.drawing_at_with_height_snap(area, growth, raw, &height_snap);
            let summary = drawing
                .placements()
                .find(|placement| placement.content == TileContent::Summary)
                .expect("the summary remains in the band");
            let summary_area = draw::content_area(frame_inner(summary.frame.clip()));
            assert_eq!(
                summary_area.height, whole_rows,
                "the summary keeps a spare row while its mate cuts at {raw}"
            );
        }
    }

    #[test]
    fn a_summary_shrink_starts_filled_and_never_reverses() {
        let (mut grid, area, growth) = exact_height_motion(&[10, 8], &[6, 12]);
        let mut heights = Vec::new();
        for raw in 0..=PROGRESS_SCALE {
            grid.measure_row_steps(
                area,
                growth,
                raw,
                |content, area| match content {
                    TileContent::Summary if area.height == u16::MAX => 15,
                    TileContent::Summary if [5, 7].contains(&area.height) => {
                        area.height.saturating_sub(1)
                    },
                    TileContent::Summary | TileContent::Group(_) => area.height,
                    TileContent::Empty(_) => 0,
                },
                |content, area| match content {
                    TileContent::Summary if [5, 7].contains(&area.height) => {
                        area.height.saturating_sub(1)
                    },
                    TileContent::Summary | TileContent::Group(_) => area.height,
                    TileContent::Empty(_) => 0,
                },
            );
            let drawing = grid.drawing_at(area, growth, raw);
            let summary = drawing
                .pieces
                .iter()
                .find(|piece| piece.placement.content == TileContent::Summary)
                .expect("the summary remains in the shrinking band");
            let content_height =
                draw::content_area(frame_inner(summary.placement.frame.clip())).height;
            let rows = if [5, 7].contains(&content_height) {
                content_height.saturating_sub(1)
            } else {
                content_height
            };
            assert_eq!(
                rows, content_height,
                "summary leaves a row at progress {raw}"
            );
            heights.push(summary.placement.frame.clip().height);
        }
        assert_eq!(heights.first().copied(), Some(9));
        assert!(
            heights.windows(2).all(|pair| pair[0] >= pair[1]),
            "the shrinking summary reverses through {heights:?}"
        );
    }

    #[test]
    fn a_content_change_keeps_residents_at_their_last_filled_heights() {
        let (mut grid, area, growth) = exact_height_motion(&[19, 27], &[27, 19]);
        let mut last_heights = vec![19, 27];
        for raw in 0..=PROGRESS_SCALE {
            let valid_heights = (PROGRESS_SCALE / 2..PROGRESS_SCALE)
                .contains(&raw)
                .then(|| last_heights.clone());
            grid.measure_row_steps(
                area,
                growth,
                raw,
                |content, area| {
                    if area.height == u16::MAX {
                        return TEST_HEIGHT;
                    }
                    let Some(valid_heights) = &valid_heights else {
                        return area.height;
                    };
                    let index = match content {
                        TileContent::Summary => 0,
                        TileContent::Group(id) => usize::try_from(*id).unwrap_or(usize::MAX),
                        TileContent::Empty(_) => return 0,
                    };
                    let framed = area
                        .height
                        .saturating_add(TILE_BORDER_ROWS)
                        .saturating_add(TILE_ROWS_READOUT_HEIGHT);
                    if valid_heights.get(index).copied() == Some(framed) {
                        area.height
                    } else {
                        area.height.saturating_sub(1)
                    }
                },
                |_, area| area.height,
            );
            let drawing = grid.drawing_at(area, growth, raw);
            let heights = drawing
                .placements()
                .map(|placement| placement.frame.clip().height)
                .collect::<Vec<_>>();
            if let Some(valid_heights) = valid_heights {
                assert_eq!(
                    heights, valid_heights,
                    "a resident leaves its last filled height at {raw}"
                );
            }
            last_heights = heights;
        }
    }

    #[test]
    fn a_column_still_tiles_its_band_while_pieces_snap() {
        let (mut grid, area, growth) = stepped_height_motion();
        let mut calls = 0;
        for raw in 0..=PROGRESS_SCALE {
            let drawing = stepped_height_drawing(&mut grid, area, growth, raw, &mut calls);
            for &band in &drawing.column_bands {
                let pieces = drawing
                    .placements()
                    .map(|placement| placement.frame.clip())
                    .filter(|piece| piece.x == band.x && piece.width == band.width)
                    .collect::<Vec<_>>();
                assert_eq!(pieces.first().map(|piece| piece.top()), Some(band.top()));
                assert_eq!(
                    pieces.last().map(|piece| piece.bottom()),
                    Some(band.bottom())
                );
                assert!(
                    pieces
                        .windows(2)
                        .all(|pair| pair[0].bottom().saturating_sub(1) == pair[1].top())
                );
            }
        }
    }

    #[test]
    fn arriving_and_leaving_pieces_snap_without_a_floor() {
        let (mut arriving, area, growth) = stepped_height_motion();
        let mut calls = 0;
        let mut arrival_below_floor = false;
        for raw in arriving.distinct_motion_steps_for_test(area, growth) {
            let drawing = stepped_height_drawing(&mut arriving, area, growth, raw, &mut calls);
            let rect = drawing
                .placements()
                .find(|placement| placement.content == TileContent::Group(2))
                .map(|placement| placement.frame.clip());
            assert!(rect.is_some(), "the arrival has one piece at {raw}");
            let rect = rect.unwrap_or_default();
            arrival_below_floor |= rect.height < MIN_TILE_HEIGHT;
            assert!(
                stepped_height_fills(&TileContent::Group(2), rect),
                "arrival at {raw}: {rect:?}"
            );
        }
        assert!(
            arrival_below_floor,
            "the arrival may collapse under the floor"
        );

        let mut leaving = TileGrid::new();
        leaving.set_view(TileView::Cells);
        leaving.set_layout(area, growth);
        leaving.sync(&tall_demands(&[1, 2]), growth);
        leaving.settle_for_test();
        leaving.collapse_queued_changes_for_test();
        leaving.sync(&tall_demands(&[1]), growth);
        let mut departure_below_floor = false;
        for raw in leaving.distinct_motion_steps_for_test(area, growth) {
            let drawing = stepped_height_drawing(&mut leaving, area, growth, raw, &mut calls);
            let rect = drawing
                .placements()
                .find(|placement| placement.content == TileContent::Group(2))
                .map(|placement| placement.frame.clip())
                .expect("the departure has one piece");
            departure_below_floor |= rect.height < MIN_TILE_HEIGHT;
            assert!(
                stepped_height_fills(&TileContent::Group(2), rect),
                "departure at {raw}: {rect:?}"
            );
        }
        assert!(
            departure_below_floor,
            "the departure may collapse under the floor"
        );

        let before = [1, 2, 3, 4, 5, 6];
        let after = [1, 2, 3, 4, 6];
        let closing_growth = redistribute(3);
        let mut closing = synced_motion(&before, &after, closing_growth);
        let start = closing.drawing_at(area, closing_growth, 0);
        let column = start.column_bands.len().saturating_sub(1);
        let start_band = start.column_bands[column];
        let starting_rows = start
            .placements()
            .filter(|placement| {
                let clip = placement.frame.clip();
                clip.x == start_band.x && clip.width == start_band.width
            })
            .map(|placement| {
                let clip = placement.frame.clip();
                (clip.y, clip.height)
            })
            .collect::<Vec<_>>();
        let middle = stepped_height_drawing(
            &mut closing,
            area,
            closing_growth,
            PROGRESS_SCALE / 2,
            &mut calls,
        );
        let middle_band = middle.column_bands[column];
        let middle_rows = middle
            .placements()
            .filter(|placement| {
                let clip = placement.frame.clip();
                clip.x == middle_band.x && clip.width == middle_band.width
            })
            .map(|placement| {
                let clip = placement.frame.clip();
                (clip.y, clip.height)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            middle_rows, starting_rows,
            "the closing column keeps its rows"
        );
    }

    #[test]
    fn changed_retained_rows_update_the_next_settled_transfer() {
        let area = Rect::new(0, 0, TEST_WIDTH, 29);
        let growth = add_new(5);
        let mut grid = TileGrid::new();
        grid.set_view(TileView::Cells);
        grid.set_layout(area, growth);
        grid.slots = (1..=4).map(Slot::Group).collect();
        grid.held = HeldCellLayout {
            rows:          row_demands(&[17, 11, 15, 15, 12]),
            focused:       FocusLocation::Departing,
            summary_span:  1,
            summary_depth: 1,
        };
        grid.measure_row_steps(
            area,
            growth,
            PROGRESS_SCALE,
            |_, area| area.height,
            |_, area| area.height,
        );
        let before = grid
            .resolved_grid(area, &grid.drawn_held(), growth)
            .cell(TABLE_CELL)
            .expect("the first pass places the summary")
            .height;

        grid.measure_row_steps(
            area,
            growth,
            PROGRESS_SCALE,
            |_, area| area.height,
            |content, area| match content {
                TileContent::Summary | TileContent::Group(2 | 3) if area.height == 4 => {
                    area.height.saturating_sub(1)
                },
                TileContent::Summary | TileContent::Group(_) | TileContent::Empty(_) => area.height,
            },
        );
        let after = grid
            .resolved_grid(area, &grid.drawn_held(), growth)
            .cell(TABLE_CELL)
            .expect("the refreshed pass places the summary")
            .height;

        assert!(after > before, "the summary receives a newly freed row");
        assert!(!grid.tick());
    }

    #[test]
    fn column_bands_tile_the_area_through_a_transition() {
        let growth = redistribute(4);
        let opening = opening_column();
        let mut closing = opening_column();
        closing.settle_for_test();
        closing.remove();

        for grid in [&opening, &closing] {
            for raw in motion_steps() {
                let bands = grid.drawing_at(test_area(), growth, raw).column_bands;
                assert_eq!(
                    bands.first().map(|band| band.left()),
                    Some(test_area().left())
                );
                assert_eq!(
                    bands.last().map(|band| band.right() - 1),
                    Some(test_area().right() - 1)
                );
                for pair in bands.windows(2) {
                    assert_eq!(pair[0].right() - 1, pair[1].left());
                }
            }
        }
    }

    #[test]
    fn pieces_in_a_column_share_their_separators_through_a_transition() {
        let growth = redistribute(4);
        let opening = opening_column();
        assert_shared_piece_rows(&opening, growth);

        let mut closing = opening_column();
        closing.settle_for_test();
        closing.remove();
        assert_shared_piece_rows(&closing, growth);

        let mut growing = seeded_grid();
        growing.sync(&quiet(&[1]), growth);
        growing.settle_for_test();
        growing.sync(&busy(&[(1, usize::from(TEST_HEIGHT))]), growth);
        assert_shared_piece_rows(&growing, growth);

        let mut crossing = seeded_grid();
        let before: Vec<u32> = (1..=15).collect();
        let after: Vec<u32> = (1..=16).collect();
        crossing.sync(&quiet(&before), growth);
        crossing.settle_for_test();
        crossing.sync(&quiet(&after), growth);
        assert_shared_piece_rows(&crossing, growth);
    }

    #[test]
    fn a_motion_frame_applies_unused_rows_to_its_own_arrangement() {
        let area = Rect::new(0, 0, TEST_WIDTH, 40);
        let growth = redistribute(4);
        let demands = |groups: &[u32]| TileDemands {
            summary:       100,
            summary_width: 0,
            groups:        groups
                .iter()
                .map(|&id| TileDemand { id, rows: 100 })
                .collect(),
        };
        let mut grid = TileGrid::new();
        grid.set_layout(area, growth);
        grid.sync(&demands(&[1, 2, 3]), growth);
        grid.settle_for_test();
        grid.sync(&demands(&[1, 3]), growth);
        let GridMotion::Moving(transition) = &grid.motion else {
            assert!(
                matches!(&grid.motion, GridMotion::Moving(_)),
                "the removed cell starts one motion"
            );
            return;
        };
        let source = Grid::new(area, &transition.held, growth, &grid.settings)
            .cell(TABLE_CELL)
            .expect("the source places the summary");

        grid.measure_row_steps(
            area,
            growth,
            PROGRESS_SCALE / 2,
            |content, area| match content {
                TileContent::Group(3) => area.height.saturating_sub(1),
                TileContent::Summary | TileContent::Group(_) | TileContent::Empty(_) => area.height,
            },
            |content, area| match content {
                TileContent::Group(3) => area.height.saturating_sub(1),
                TileContent::Summary | TileContent::Group(_) | TileContent::Empty(_) => area.height,
            },
        );

        let destination = grid
            .resolved_grid(area, &grid.drawn_held(), growth)
            .cell(TABLE_CELL)
            .expect("the destination places the summary");
        let summary_at = |raw| {
            grid.drawing_at(area, growth, raw)
                .pieces
                .into_iter()
                .find(|piece| piece.placement.content == TileContent::Summary)
                .map(|piece| piece.placement.frame.rect())
                .expect("the frame places the summary")
        };

        assert_eq!(summary_at(0), source);
        assert_eq!(summary_at(PROGRESS_SCALE), destination);
    }

    #[test]
    fn a_cell_claimed_during_an_opening_stays_in_its_transition_column() {
        let growth = redistribute(4);
        let mut grid = opening_column();
        let opening_from = match &grid.motion {
            GridMotion::Moving(transition) => Some(transition.from.clone()),
            GridMotion::Settled => None,
        };
        assert!(opening_from.is_some(), "the column opening is in flight");
        let opening_from = opening_from.unwrap_or_default();

        grid.sync(&quiet(&[1, 2, 3, 99]), growth);
        let still_from = match &grid.motion {
            GridMotion::Moving(transition) => Some(transition.from.clone()),
            GridMotion::Settled => None,
        };
        assert!(
            still_from.is_some(),
            "claiming the cell preserves the opening"
        );
        let still_from = still_from.unwrap_or_default();
        assert_eq!(still_from, opening_from);
        for raw in motion_steps() {
            assert!(
                grid.drawing_at(test_area(), growth, raw)
                    .placements()
                    .all(|placement| placement.content != TileContent::Group(99)),
                "the claim waits for the opening at {raw}"
            );
        }

        grid.advance();
        for raw in motion_steps() {
            let claimed = grid
                .drawing_at(test_area(), growth, raw)
                .placements()
                .filter(|placement| placement.content == TileContent::Group(99))
                .count();
            assert_eq!(claimed, 1, "one claimed piece is drawn at {raw}");
        }
    }

    /// A cell is placed where there is room for it, which need not be
    /// where it belongs. Whatever order the cells were placed in, they
    /// end up standing in the order the demands name them -- otherwise
    /// a command that opened its cell early sits above one that started
    /// before it, for as long as both live.
    #[test]
    fn the_cells_stand_in_the_order_they_are_demanded_in() {
        let mut grid = seeded_grid();
        grid.sync(&quiet(&[8]), redistribute(4));
        grid.settle_for_test();
        grid.sync(&quiet(&[7, 8]), redistribute(4));
        grid.settle_for_test();

        assert_eq!(
            shown(&grid),
            vec![TileContent::Group(7), TileContent::Group(8),]
        );
    }

    /// Every piece leaves with a closing column at its starting rows,
    /// including when a wide summary has shortened the column.
    #[test]
    fn no_piece_in_a_closing_column_changes_height() {
        let area = test_area();
        let before = [1, 2, 3, 4, 5, 6];
        let after = [1, 2, 3, 4, 6];
        let ordinary_growth = redistribute(3);
        let ordinary = synced_motion(&before, &after, ordinary_growth);

        let covered_growth = widening(3);
        let mut covered = seeded_grid();
        covered.set_layout(area, covered_growth);
        covered.sync(&wide_summary(&before, u16::MAX), covered_growth);
        covered.settle_for_test();
        covered.sync(&wide_summary(&after, u16::MAX), covered_growth);

        for (label, grid, growth, shortened) in [
            ("full-height", ordinary, ordinary_growth, false),
            ("under the summary", covered, covered_growth, true),
        ] {
            let start = grid.drawing_at(area, growth, 0);
            assert_eq!(start.column_bands.len(), 3, "{label} column count");
            let column = start.column_bands.len() - 1;
            let start_band = start.column_bands[column];
            assert_eq!(
                start_band.top() > area.top(),
                shortened,
                "{label} starting top"
            );
            let starting_rows = start
                .placements()
                .filter(|placement| {
                    let clip = placement.frame.clip();
                    clip.x == start_band.x && clip.width == start_band.width
                })
                .map(|placement| {
                    let rect = placement.frame.rect();
                    let clip = placement.frame.clip();
                    (
                        placement.content.clone(),
                        rect.y,
                        rect.height,
                        clip.y,
                        clip.height,
                        placement.frame.shift(),
                    )
                })
                .collect::<Vec<_>>();
            assert!(starting_rows.len() > 1, "{label} has stacked pieces");

            for raw in motion_steps() {
                let drawing = grid.drawing_at(area, growth, raw);
                let band = drawing.column_bands[column];
                let rows = drawing
                    .placements()
                    .filter(|placement| {
                        let clip = placement.frame.clip();
                        clip.x == band.x && clip.width == band.width
                    })
                    .map(|placement| {
                        let rect = placement.frame.rect();
                        let clip = placement.frame.clip();
                        (
                            placement.content.clone(),
                            rect.y,
                            rect.height,
                            clip.y,
                            clip.height,
                            placement.frame.shift(),
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(rows, starting_rows, "{label} at raw {raw}");
                assert_eq!(
                    (band.top(), band.bottom()),
                    (start_band.top(), start_band.bottom()),
                    "{label} band at raw {raw}"
                );
            }
        }
    }

    /// The same cell in a column the grid keeps does slide off its
    /// edge, which is the snake every other close is drawn as.
    #[test]
    fn a_cell_leaving_a_column_that_stays_slides_off_its_edge() {
        let area = test_area();
        let growth = redistribute(4);
        let before = (1..=15).collect::<Vec<_>>();
        let after = (1..=16).collect::<Vec<_>>();
        let grid = synced_motion(&before, &after, growth);
        let drawing = grid.drawing_at(area, growth, PROGRESS_SCALE / 2);
        let leaving = drawing
            .placements()
            .filter(|placement| placement.content == TileContent::Group(4))
            .find(|placement| placement.frame.shift() < 0)
            .expect("the piece leaving travels upward");

        assert_eq!(
            i32::from(leaving.frame.rect().bottom()) + leaving.frame.shift(),
            i32::from(leaving.frame.clip().bottom()),
            "its bottom border stays on the divider it leaves through"
        );
    }

    #[test]
    fn a_middle_departure_starts_on_its_before_rows_between_its_neighbours() {
        let mut grid = seeded_grid();
        grid.sync(&quiet(&[7, 8, 9]), redistribute(4));
        grid.settle_for_test();
        grid.sync(&quiet(&[7, 9]), redistribute(4));

        let drawing = grid.drawing_at(test_area(), redistribute(4), 0);
        let placement = |content| {
            drawing
                .placements()
                .find(|placement| placement.content == content)
                .expect("the transition still draws this command")
        };
        let above = placement(TileContent::Group(7));
        let survivor = placement(TileContent::Group(9));
        let departing = placement(TileContent::Group(8));
        let band = drawing
            .column_bands
            .first()
            .copied()
            .expect("the transition has a column");

        assert_eq!(
            departing.frame.clip().top(),
            above.frame.clip().bottom() - 1,
            "the departure shares its upper separator"
        );
        assert_eq!(
            departing.frame.clip().bottom() - 1,
            survivor.frame.clip().top(),
            "the departure shares its lower separator"
        );
        assert_eq!(
            survivor.frame.clip().bottom(),
            band.bottom(),
            "the last survivor reaches the column floor"
        );
        assert_eq!(
            departing.frame.clip(),
            Grid::new(
                test_area(),
                &even(4),
                redistribute(4),
                &TileSettings::default(),
            )
            .cell(3)
            .expect("the before grid has the departing cell"),
            "the departing piece begins on its settled before rect"
        );
    }

    #[test]
    fn a_command_refused_in_a_small_window_opens_when_there_is_room() {
        let growth = TileGrowth::default();
        let cells = StubCells::new([1, 2]);
        let mut grid = TileGrid::new();
        grid.set_min_tile_width(TEST_TILE_WIDTH);
        let small = Rect::new(0, 0, 30, TITLE_AREA.height);
        let mut buffer = Buffer::empty(small);
        draw_tile_grid(
            &mut buffer,
            &mut grid,
            small,
            growth,
            TileGridContents::Shown,
            &cells,
            ColorMode::Colored,
        );
        grid.settle_for_test();
        assert_eq!(grid.placements(small, growth).len(), 1);

        let large = Rect::new(0, 0, 100, TITLE_AREA.height);
        buffer = Buffer::empty(large);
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
        assert_eq!(grid.placements(large, growth).len(), 3);
    }
}
