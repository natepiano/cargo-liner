use ratatui::layout::Rect;
use tui_pane::GpuUsage;
use tui_pane::Region;
use tui_pane::Size;
use tui_pane::ViewportOverflow;

use crate::tui::panes::constants::CPU_BREAKDOWN_ROWS;
use crate::tui::panes::constants::CPU_GPU_ROWS;
use crate::tui::panes::constants::CPU_PINNED_HEAD_ROWS;

const CORE_BAND_INDEX: usize = 1;

/// The GPU section expands only when the platform has metrics to show.
#[derive(Clone, Copy)]
pub(super) enum GpuRows {
    Unavailable,
    Metrics,
}

impl GpuRows {
    pub(super) const fn count(self) -> usize {
        match self {
            Self::Unavailable => 1,
            Self::Metrics => CPU_GPU_ROWS,
        }
    }
}

impl From<GpuUsage> for GpuRows {
    fn from(gpu: GpuUsage) -> Self {
        #[cfg(target_os = "macos")]
        let has_metrics = gpu.core_count.is_some()
            || gpu.device_percent.is_some()
            || gpu.renderer_percent.is_some()
            || gpu.tiler_percent.is_some();
        #[cfg(not(target_os = "macos"))]
        let has_metrics = gpu.device_percent.is_some();
        if has_metrics {
            Self::Metrics
        } else {
            Self::Unavailable
        }
    }
}

/// Resolved rects for one CPU frame. The `CPU cores` count and `Total`
/// utilization rows are pinned at the top; the cores band is the `Fill` box
/// and scrolls; the breakdown rows and GPU follow. `band_offset` is the cores
/// band's scroll position, held across frames so the cursor stays visible.
pub(super) struct CpuPanelLayout {
    pub(super) core_count:     usize,
    pub(super) core_count_row: Rect,
    pub(super) total:          Rect,
    pub(super) cores:          Rect,
    pub(super) cores_divider:  Rect,
    pub(super) system:         Rect,
    pub(super) user:           Rect,
    pub(super) idle:           Rect,
    pub(super) gpu_divider:    Rect,
    pub(super) gpu:            Rect,
    pub(super) gpu_rows:       GpuRows,
    pub(super) band_offset:    usize,
    pager_anchor:              usize,
}

impl CpuPanelLayout {
    pub(super) fn new(
        inner: Rect,
        core_count: usize,
        gpu_rows: GpuRows,
        cursor_pos: usize,
        prior_offset: usize,
    ) -> Self {
        // `cpu_region(...).place` applies `prior_offset` only to region 1, the core band;
        // the pinned regions never scroll.
        let region = cpu_region(core_count, gpu_rows);
        let placed = region.place(inner, cursor_pos, &[0, prior_offset, 0, 0]);
        let band_offset = placed[CORE_BAND_INDEX].scroll_offset;
        let pager_anchor = match region.locate(cursor_pos) {
            Some((CORE_BAND_INDEX, row)) => row,
            _ => band_offset,
        };
        let head = placed[0].content;
        let head_row = |offset: u16| Rect {
            y: head.y.saturating_add(offset),
            height: 1,
            ..head
        };
        let breakdown = placed[2].content;
        let breakdown_row = |offset: u16| Rect {
            y: breakdown.y.saturating_add(offset),
            height: 1,
            ..breakdown
        };
        Self {
            core_count,
            core_count_row: head_row(0),
            total: head_row(1),
            cores: placed[CORE_BAND_INDEX].content,
            cores_divider: placed[2].chrome,
            system: breakdown_row(0),
            user: breakdown_row(1),
            idle: breakdown_row(2),
            gpu_divider: placed[3].chrome,
            gpu: placed[3].content,
            gpu_rows,
            band_offset,
            pager_anchor,
        }
    }

    /// Number of core rows visible in the band this frame.
    pub(super) fn band_visible(&self) -> usize { usize::from(self.cores.height) }
}

/// The CPU pane's box tree: a pinned aggregate row, the scrolling cores band
/// (the one `Fill` box), the System/User/Idle breakdown (a rule above it), and
/// the GPU row (a rule above it). Rebuilt each frame from the live core count.
fn cpu_region(core_count: usize, gpu_rows: GpuRows) -> Region {
    let cores = Region::rows(core_count, Size::Fill);
    Region::stack(vec![
        Region::rows(CPU_PINNED_HEAD_ROWS, Size::Fixed),
        cores,
        Region::rows(CPU_BREAKDOWN_ROWS, Size::Fixed).rule(),
        Region::rows(gpu_rows.count(), Size::Fixed).rule(),
    ])
}

/// Use the core row that `Region::locate` finds as the pager anchor.
/// Use `CpuPanelLayout::band_offset` when the cursor is outside the core band.
pub(super) fn cores_overflow(layout: &CpuPanelLayout) -> ViewportOverflow {
    ViewportOverflow::new(
        layout.core_count,
        layout.band_offset,
        layout.band_visible().max(1),
        layout.pager_anchor,
    )
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::GpuRows;
    use super::cpu_region;

    // With `GpuRows::Metrics`, `cpu_region` pins 11 rows on macOS and 8 rows on other platforms.
    // At height 14, the core band has 3 rows on macOS and 6 rows on other platforms.
    // The `CpuPane` pager uses the bottom border.
    fn cores_offset(inner_height: u16, cursor: usize, prior: usize) -> usize {
        let inner = Rect {
            x:      0,
            y:      0,
            width:  20,
            height: inner_height,
        };
        cpu_region(15, GpuRows::Metrics).place(inner, cursor, &[0, prior, 0, 0])[1].scroll_offset
    }

    #[test]
    fn band_offset_tracks_cursor_inside_the_band() {
        // `cores_offset(14, 14, 0)` places logical cursor 14 (core-band row 12) on the last full
        // page.
        #[cfg(target_os = "macos")]
        assert_eq!(cores_offset(14, 14, 0), 10);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(cores_offset(14, 14, 0), 7);
    }

    #[test]
    fn band_offset_holds_prior_on_a_pinned_head_row() {
        // `cores_offset(14, 0, 7)` retains prior offset 7 because logical cursor 0 is the pinned
        // core-count row outside the band.
        assert_eq!(cores_offset(14, 0, 7), 7);
    }

    #[test]
    fn band_offset_holds_prior_on_a_pinned_tail_row() {
        // `cores_offset(14, 17, 20)` keeps the prior offset for breakdown cursor 17 outside the
        // band, clamped to its last page (15 minus visible core rows).
        #[cfg(target_os = "macos")]
        assert_eq!(cores_offset(14, 17, 20), 12);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(cores_offset(14, 17, 20), 9);
    }

    #[test]
    fn band_offset_is_zero_when_every_core_fits() {
        // `cores_offset` returns zero when the core band fits all 15 cores, regardless of cursor.
        #[cfg(target_os = "macos")]
        assert_eq!(cores_offset(26, 14, 0), 0);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(cores_offset(23, 14, 0), 0);
    }
}
