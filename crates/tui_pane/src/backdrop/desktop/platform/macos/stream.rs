//! A process-global registry of one persistent `ScreenCaptureKit` stream per display.
//!
//! [`capture_display_bgra`] pulls the newest frame for a display, opening or reopening its stream
//! when the windows it excludes, its output size, or its liveness change. The wedge-prone
//! window-server call happens once at open -- bounded by [`drive_until`] so it cannot hang the
//! worker thread -- and every steady-state pull is a lock-free read of an already-delivered frame,
//! so several instances capturing the same display never stall one another. A `ScreenCaptureKit`
//! session is multi-client, so each process captures the shared display on its own.

use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;
use std::thread::Thread;
use std::thread::park_timeout;
use std::time::Instant;

use screencapturekit::async_api::AsyncSCShareableContent;
use screencapturekit::async_api::AsyncSCStream;
use screencapturekit::cm::CMSampleBufferExt;
use screencapturekit::cv::CVPixelBufferLockFlags;
use screencapturekit::cv::CVPixelBufferLockGuard;
use screencapturekit::shareable_content::SCWindow;
use screencapturekit::stream::configuration::PixelFormat;
use screencapturekit::stream::configuration::SCStreamConfiguration;
use screencapturekit::stream::content_filter::SCContentFilter;
use screencapturekit::stream::output_type::SCStreamOutputType;

use super::constants::CAPTURE_BYTES_PER_PIXEL;
use super::constants::STREAM_BUFFER_CAPACITY;
use super::constants::STREAM_FIRST_FRAME_DEADLINE;
use super::constants::STREAM_FRAME_POLL_INTERVAL;
use super::constants::STREAM_MAX_FPS;
use super::constants::STREAM_OPEN_DEADLINE;
use super::constants::STREAM_OPEN_LOCK_FILE;
use super::constants::STREAM_OPEN_POLL_INTERVAL;
use super::constants::STREAM_QUEUE_DEPTH;
use crate::backdrop::desktop::CaptureFailure;

/// How [`drive_until`] ended.
enum DriveOutcome<T> {
    /// The future resolved to this value.
    Resolved(T),
    /// `stopped` reported the stream closed before the future resolved.
    Stopped,
    /// The deadline passed before the future resolved.
    TimedOut,
}

/// Wakes the thread parked in [`drive_until`] when the polled future's completion callback fires.
struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) { self.0.unpark(); }
}

enum CaptureStreamLiveness {
    Running,
    Stopped { reason: String },
}

enum CaptureOpenSerialization {
    Unserialized,
    Locked(File),
}

enum StreamOpenFailure {
    ContentUnavailable,
    DisplayUnavailable,
    ClosedBeforeStart,
    StartFailed,
    StoppedDuringOpen,
    TimedOut,
}

enum FramePull {
    NoNewFrame,
    Ready {
        bytes:  Vec<u8>,
        width:  usize,
        height: usize,
    },
    Unreadable,
}

enum FramePixelAccessFailure {
    MappingUnavailable,
}

enum LastGoodCaptureFrame {
    AwaitingFirstFrame,
    Available {
        bytes:  Vec<u8>,
        width:  usize,
        height: usize,
    },
}

/// A running `ScreenCaptureKit` capture session for one display.
///
/// Wraps the crate's [`AsyncSCStream`]: its bounded sample buffer keeps the newest frame, which
/// [`try_frame`] pops without blocking, and its delegate records why the system stopped the
/// stream, which [`ScreenCaptureStream::liveness`] reports. Dropping it stops the capture.
struct ScreenCaptureStream {
    /// The crate's async capture stream, driven by hand at open and read without blocking after.
    stream: AsyncSCStream,
}

impl ScreenCaptureStream {
    /// Report whether the registry must reopen this stream.
    /// A display disconnect, permission loss, or another capture start can stop the stream.
    fn liveness(&self) -> CaptureStreamLiveness {
        if self.stream.is_closed() {
            CaptureStreamLiveness::Stopped {
                reason: stop_message(&self.stream),
            }
        } else {
            CaptureStreamLiveness::Running
        }
    }
}

impl Drop for ScreenCaptureStream {
    fn drop(&mut self) {
        // `AsyncSCStream::stop_capture` starts the stop eagerly; the future is dropped unawaited so
        // a slow or wedged stop never blocks this thread.
        drop(self.stream.stop_capture());
    }
}

/// One display's persistent capture stream and the last good frame read from it.
struct DisplayStream {
    /// The running capture session for this display.
    stream:          ScreenCaptureStream,
    /// The window ids excluded when the stream was opened, sorted and deduplicated; a change
    /// reopens the stream.
    excluded:        Vec<u32>,
    /// The configured output size in display points; a change reopens the stream.
    dimensions:      (u32, u32),
    /// The last good tightly-packed BGRA frame with its width and height, kept so a static desktop
    /// still reports success.
    last_good_frame: LastGoodCaptureFrame,
}

/// One persistent capture stream per display, keyed by `CGDirectDisplayID`.
static STREAMS: OnceLock<Mutex<HashMap<u32, DisplayStream>>> = OnceLock::new();

/// The delegate-recorded stop error, or a fallback when the stream closed without one.
fn stop_message(stream: &AsyncSCStream) -> String {
    stream.take_error().map_or_else(
        || "the system stopped the stream".to_string(),
        |error| error.to_string(),
    )
}

/// Polls `future` on the calling thread until it resolves, `stopped` returns true, or `deadline`
/// passes.
///
/// Parks between polls for at most [`STREAM_OPEN_POLL_INTERVAL`] so `stopped` and the deadline are
/// rechecked even when no completion callback ever fires -- the bound a blocking
/// `SCStream::start_capture` lacks, and the reason this drives the async surface by hand.
fn drive_until<F: Future>(
    future: F,
    deadline: Instant,
    mut stopped: impl FnMut() -> bool,
) -> DriveOutcome<F::Output> {
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return DriveOutcome::Resolved(output);
        }
        if stopped() {
            return DriveOutcome::Stopped;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return DriveOutcome::TimedOut;
        }
        park_timeout(remaining.min(STREAM_OPEN_POLL_INTERVAL));
    }
}

/// Wait for other processes and threads to release `STREAM_OPEN_LOCK_FILE`.
/// Hold the lock during setup. If creation or locking fails, continue without the lock.
fn acquire_open_lock() -> CaptureOpenSerialization {
    if let Ok(lock) = File::create(std::env::temp_dir().join(STREAM_OPEN_LOCK_FILE))
        && lock.lock().is_ok()
    {
        CaptureOpenSerialization::Locked(lock)
    } else {
        CaptureOpenSerialization::Unserialized
    }
}

/// Opens the persistent capture stream for `display_id`, excluding the windows named by
/// `excluded_ids` and delivering frames sized to `output_size` (display points), then starts it.
///
/// Runs synchronously on the caller's disposable worker thread; [`drive_until`] bounds every await
/// under [`STREAM_OPEN_DEADLINE`], so an open the system abandons mid-start reports an error
/// instead of wedging the thread the way a blocking `SCStream::start_capture` would.
///
/// # Errors
/// Returns [`StreamOpenFailure`] when the shareable content cannot be read, the display is missing
/// from it (also the case when Screen Recording permission is denied), the stream cannot be
/// started, the system stops the stream mid-start, or the deadline passes.
fn open_stream(
    display_id: u32,
    excluded_ids: &[u32],
    output_size: (u32, u32),
) -> Result<ScreenCaptureStream, StreamOpenFailure> {
    // Hold `serialization` through setup and cleanup across displays and processes.
    // Concurrent opens can confirm a start without delivering frames.
    // Acquire the lock before the deadline so the wait does not reduce setup time.
    let serialization = acquire_open_lock();
    let opened = {
        let deadline = Instant::now() + STREAM_OPEN_DEADLINE;

        let content = match drive_until(AsyncSCShareableContent::get(), deadline, || false) {
            DriveOutcome::Resolved(Ok(content)) => content,
            DriveOutcome::Resolved(Err(_)) => return Err(StreamOpenFailure::ContentUnavailable),
            DriveOutcome::Stopped => return Err(StreamOpenFailure::StoppedDuringOpen),
            DriveOutcome::TimedOut => return Err(StreamOpenFailure::TimedOut),
        };
        let display = content
            .displays()
            .into_iter()
            .find(|display| display.display_id() == display_id)
            .ok_or(StreamOpenFailure::DisplayUnavailable)?;
        let excluded_windows = content
            .windows()
            .into_iter()
            .filter(|window| excluded_ids.contains(&window.window_id()))
            .collect::<Vec<SCWindow>>();
        let excluded_refs = excluded_windows.iter().collect::<Vec<&SCWindow>>();

        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&excluded_refs)
            .build();
        let configuration = SCStreamConfiguration::new()
            .with_width(output_size.0)
            .with_height(output_size.1)
            .with_pixel_format(PixelFormat::BGRA)
            .with_queue_depth(STREAM_QUEUE_DEPTH)
            .with_fps(STREAM_MAX_FPS)
            .with_shows_cursor(false);

        let stream = AsyncSCStream::new(
            &filter,
            &configuration,
            STREAM_BUFFER_CAPACITY,
            SCStreamOutputType::Screen,
        );
        if stream.is_closed() {
            return Err(StreamOpenFailure::ClosedBeforeStart);
        }
        match drive_until(stream.start_capture(), deadline, || stream.is_closed()) {
            DriveOutcome::Resolved(Ok(())) => Ok(ScreenCaptureStream { stream }),
            DriveOutcome::Resolved(Err(_)) => Err(StreamOpenFailure::StartFailed),
            DriveOutcome::Stopped => Err(StreamOpenFailure::StoppedDuringOpen),
            DriveOutcome::TimedOut => Err(StreamOpenFailure::TimedOut),
        }
    };
    if let CaptureOpenSerialization::Locked(lock) = serialization {
        drop(lock);
    }
    opened
}

/// Read the newest sample as tightly packed BGRA bytes with its pixel dimensions.
/// Distinguish an absent sample from a sample that the stream cannot read.
fn try_frame(stream: &ScreenCaptureStream) -> FramePull {
    let Some(sample) = stream.stream.try_next() else {
        return FramePull::NoNewFrame;
    };
    let Some(pixel_buffer) = sample.pixel_buffer() else {
        return FramePull::Unreadable;
    };
    let Ok(pixels) = pixel_buffer.lock(CVPixelBufferLockFlags::READ_ONLY) else {
        return FramePull::Unreadable;
    };
    tightly_packed_frame(&pixels).map_or(FramePull::Unreadable, |(bytes, width, height)| {
        FramePull::Ready {
            bytes,
            width,
            height,
        }
    })
}

/// Copies the locked pixel buffer into owned bytes, dropping any per-row padding `CoreVideo` adds
/// beyond `width * CAPTURE_BYTES_PER_PIXEL`.
#[expect(
    unsafe_code,
    reason = "screencapturekit exposes the locked pixel bytes only through an unsafe slice view"
)]
fn tightly_packed_frame(
    pixels: &CVPixelBufferLockGuard,
) -> Result<(Vec<u8>, usize, usize), FramePixelAccessFailure> {
    let width = pixels.width();
    let height = pixels.height();
    let row_bytes = width * CAPTURE_BYTES_PER_PIXEL;

    // SAFETY: `pixels` holds a read-only lock on the buffer for as long as the slice is borrowed
    // here, so CoreVideo keeps the mapping allocated and in place. Nothing in this process writes
    // to it, and the guard is the only handle that could unlock it.
    let bytes = unsafe { pixels.as_slice() }.ok_or(FramePixelAccessFailure::MappingUnavailable)?;
    let mut data = Vec::with_capacity(row_bytes * height);
    for row in bytes.chunks_exact(pixels.bytes_per_row()) {
        data.extend_from_slice(&row[..row_bytes]);
    }

    Ok((data, width, height))
}

/// Captures the desktop on `display_id` as tightly-packed BGRA, opening or reopening the display's
/// persistent stream as needed and returning the newest frame.
///
/// `display_id` is the `CGDirectDisplayID`, which equals `SCDisplay::display_id()`. `output_size`
/// is the display's bounds in points (see the point-size contract in the parent module).
/// `excluded_window_ids` names every window the terminal emulator owns, which the stream's content
/// filter leaves out. `access_granted` is [`screen_capture_access_is_granted`], used only to
/// classify an open failure as a permission problem rather than a capture one.
///
/// Returns the BGRA bytes with their width, height, and row stride (`width *
/// CAPTURE_BYTES_PER_PIXEL`), or the capture stage that failed.
///
/// The registry mutex is held for the whole call: the monitor drives one attempt at a time on a
/// single worker thread, so there is no contention to optimize, and holding it keeps the
/// per-display entry consistent.
///
/// [`screen_capture_access_is_granted`]: super::capture::screen_capture_access_is_granted
pub(super) fn capture_display_bgra(
    display_id: u32,
    output_size: (u32, u32),
    excluded_window_ids: &[u32],
    access_granted: bool,
) -> Result<(Vec<u8>, usize, usize, usize), CaptureFailure> {
    let mut excluded = excluded_window_ids.to_vec();
    excluded.sort_unstable();
    excluded.dedup();

    let streams = STREAMS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = streams.lock().unwrap_or_else(PoisonError::into_inner);

    // `reopen` requests a new `DisplayStream` when none exists, when its exclusions or output size
    // no longer match what is asked for, or when the system has stopped it.
    let reopen = map.get(&display_id).is_none_or(|display_stream| {
        display_stream.excluded != excluded
            || display_stream.dimensions != output_size
            || match display_stream.stream.liveness() {
                CaptureStreamLiveness::Running => false,
                CaptureStreamLiveness::Stopped { reason } => {
                    drop(reason);
                    true
                },
            }
    });
    if reopen {
        map.remove(&display_id);
        let stream = open_stream(display_id, &excluded, output_size).map_err(|_| {
            if access_granted {
                CaptureFailure::DisplayCaptureFailed
            } else {
                CaptureFailure::ScreenRecordingAccessNotGranted
            }
        })?;
        map.insert(
            display_id,
            DisplayStream {
                stream,
                excluded,
                dimensions: output_size,
                last_good_frame: LastGoodCaptureFrame::AwaitingFirstFrame,
            },
        );
    }

    // `entry` is present by construction -- just inserted, or the pre-existing entry that did not
    // reopen. The fallback keeps this lint-clean without an `expect`, and never triggers.
    let Some(display_stream) = map.get_mut(&display_id) else {
        return Err(CaptureFailure::DisplayCaptureFailed);
    };

    // A freshly opened `entry.stream` has delivered nothing yet, so its first pull is polled up to
    // the `STREAM_FIRST_FRAME_DEADLINE`. `ScreenCaptureKit` only delivers a frame when the content
    // changes (or at the capped rate), so a later pull over a static desktop returns nothing
    // and `display_stream.last_good_frame` stands in -- keeping every attempt a success while a
    // genuine change still refreshes it.
    let fresh = matches!(
        display_stream.last_good_frame,
        LastGoodCaptureFrame::AwaitingFirstFrame
    );
    let mut frame = try_frame(&display_stream.stream);
    if !matches!(frame, FramePull::Ready { .. }) && fresh {
        let deadline = Instant::now() + STREAM_FIRST_FRAME_DEADLINE;
        while !matches!(frame, FramePull::Ready { .. }) && Instant::now() < deadline {
            park_timeout(STREAM_FRAME_POLL_INTERVAL);
            frame = try_frame(&display_stream.stream);
        }
    }
    if let FramePull::Ready {
        bytes,
        width,
        height,
    } = frame
    {
        display_stream.last_good_frame = LastGoodCaptureFrame::Available {
            bytes,
            width,
            height,
        };
    }

    // `captured` clones the frame out of the guarded `map` into owned bytes, then the guard is
    // dropped before returning -- the registry mutex is held no longer than the copy needs it.
    let captured = match &display_stream.last_good_frame {
        LastGoodCaptureFrame::AwaitingFirstFrame => Err(CaptureFailure::DisplayCaptureFailed),
        LastGoodCaptureFrame::Available {
            bytes,
            width,
            height,
        } => Ok((
            bytes.clone(),
            *width,
            *height,
            *width * CAPTURE_BYTES_PER_PIXEL,
        )),
    };
    drop(map);
    captured
}
