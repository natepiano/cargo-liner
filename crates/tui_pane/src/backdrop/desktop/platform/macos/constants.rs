use std::time::Duration;

/// How many bytes one pixel of the captured image occupies.
pub(super) const CAPTURE_BYTES_PER_PIXEL: usize = 4;
/// Where the alpha channel sits in the captured RGBA pixel.
pub(super) const CAPTURE_ALPHA: usize = 3;
/// Where the red channel sits in the captured RGBA pixel.
pub(super) const CAPTURE_RED: usize = 0;
/// Where the green channel sits in the captured RGBA pixel.
pub(super) const CAPTURE_GREEN: usize = 1;
/// Where the blue channel sits in the captured RGBA pixel.
pub(super) const CAPTURE_BLUE: usize = 2;

/// The lock file every capturing process of this user serializes stream opens through, joined onto
/// the per-user temporary directory.
pub(super) const STREAM_OPEN_LOCK_FILE: &str = "tui_pane-desktop-capture-open.lock";
/// How long an opening stream parks between future polls, bounding how stale its deadline and
/// stream-stopped checks can be.
pub(super) const STREAM_OPEN_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Deadline bounding one stream open -- the shareable-content read plus the start-capture
/// confirmation -- held under the open lock. Below twice the monitor's five-second
/// `CAPTURE_ATTEMPT_DEADLINE`, so a slow first open costs at most one tolerated stall rather than a
/// worker replacement.
pub(super) const STREAM_OPEN_DEADLINE: Duration = Duration::from_secs(8);
/// How long a freshly opened stream is polled for its first frame, with no lock held, before the
/// attempt gives up.
pub(super) const STREAM_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(3);
/// How long a first-frame poll parks between frame pulls.
pub(super) const STREAM_FRAME_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How many samples the crate's async buffer holds; newest-wins is fine at the backdrop's roughly
/// once-a-second refresh.
pub(super) const STREAM_BUFFER_CAPACITY: usize = 2;
/// How many frames `ScreenCaptureKit` queues before dropping the oldest.
pub(super) const STREAM_QUEUE_DEPTH: u32 = 3;
/// The most frames a second `ScreenCaptureKit` delivers; the backdrop refreshes about once a
/// second.
pub(super) const STREAM_MAX_FPS: u32 = 2;

/// The `TERM_PROGRAM` value for iTerm2 in the window name tests.
#[cfg(test)]
pub(super) const CAPTURE_TERM_PROGRAM: &str = "iTerm.app";
/// What `SCRunningApplication` calls iTerm2.
#[cfg(test)]
pub(super) const CAPTURE_APPLICATION: &str = "iTerm2";
/// iTerm2's bundle identifier.
#[cfg(test)]
pub(super) const CAPTURE_BUNDLE: &str = "com.googlecode.iterm2";
