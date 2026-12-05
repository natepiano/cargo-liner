//! Non-color framework constants. Color values moved to the theme
//! system (`theme::accessors` + per-role functions re-exported at
//! crate root) so they can be swapped at runtime.

use std::time::Duration;

use crate::activity::FrameCycle;

/// Bytes per kibibyte.
pub const BYTES_PER_KIB: u64 = 1024;
/// Bytes per mebibyte.
pub const BYTES_PER_MIB: u64 = 1024 * 1024;
/// Bytes per gibibyte.
pub const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;

/// Block border costs 2 horizontal characters (left + right).
pub const BLOCK_BORDER_WIDTH: usize = 2;

/// Tick interval between render polls.
///
/// Under the refresh interval of the displays this runs on, so that
/// every one of their refreshes has a frame it has not already shown.
/// A terminal app cannot wait on the vertical blank, and a loop slower
/// than the display holds some frames for one refresh and some for
/// two -- which at animation speeds the eye reads as hesitation rather
/// than as travel.
pub const FRAME_POLL_MILLIS: u64 = 8;

/// Seconds in one minute.
pub(crate) const SECONDS_PER_MINUTE: u64 = 60;

/// Default entrance and exit duration for toast animations.
pub(crate) const TOAST_ANIMATION_MILLIS: u64 = 150;
/// Elapsed time threshold where toast labels switch to minute formatting.
pub(crate) const TOAST_ELAPSED_MINUTE_MILLIS: u128 = 60_000;
/// Elapsed time threshold where toast labels switch from milliseconds to seconds.
pub(crate) const TOAST_ELAPSED_SECONDS_MILLIS: u128 = 10_000;
/// Marks text cut to the cells its drawing area leaves for it.
pub(crate) const ELISION: &str = "…";
/// Horizontal body padding inside each toast border.
pub(crate) const TOAST_BODY_HORIZONTAL_PADDING: u16 = 1;
/// Remaining horizontal room below which a toast fills its area.
pub(crate) const TOAST_FULL_WIDTH_SLACK: u16 = 8;
/// Cleared cells between a toast card and each horizontal edge of its draw area.
pub(crate) const TOAST_SIDE_GAP: u16 = 1;
/// Cleared rows around toast cards and between cards in a stack.
pub(crate) const TOAST_ROW_GAP: u16 = 1;
/// Guard the `TOAST_ROW_GAP` reserve in `render_toasts`.
/// Keep three body rows and two border rows before reserving the gap.
pub(crate) const MIN_PANE_ROWS_WITH_EDGE_GAP: u16 = 6;

/// Characters after which an overlong word may wrap.
pub(crate) const WRAP_BREAK_AFTER: &str = "/-=_.:,";
/// Preferred boundary inside an overlong hyphenated word.
pub(crate) const WRAP_HYPHEN: char = '-';

/// Indent for a popup section header, and for anything else standing at
/// the same level -- the working-directory headings over cargo-tile's
/// tables among them.
pub const SECTION_HEADER_INDENT: &str = " ";
/// Indent for the items under a popup section header.
pub const SECTION_ITEM_INDENT: &str = " ";

// `ACTIVITY_SPINNER` uses `ACTIVITY_SPINNER_FRAMES` for framework activity.
/// Default framework activity-spinner cycle.
pub const ACTIVITY_SPINNER: FrameCycle =
    FrameCycle::new(ACTIVITY_SPINNER_FRAMES, Duration::from_millis(1200));
/// Default framework activity-spinner frames.
const ACTIVITY_SPINNER_FRAMES: &[&str] = &[
    "⠉⠉", "⠈⠙", "⠀⠹", "⠀⢸", "⠀⣰", "⢀⣠", "⣀⣀", "⣄⡀", "⣆⠀", "⡇⠀", "⠏⠀", "⠋⠁",
];

/// xterm RGB values for the 16 named ANSI colors.
#[cfg(any(test, feature = "contrast-test"))]
pub(crate) const XTERM_ANSI_COLORS: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];
/// xterm channel levels for the 6x6x6 indexed color cube.
#[cfg(any(test, feature = "contrast-test"))]
pub(crate) const XTERM_CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

#[cfg(not(windows))]
pub(crate) const ENVRC: &str = ".envrc";
