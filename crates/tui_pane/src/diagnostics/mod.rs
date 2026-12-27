//! Framework-provided observability primitives.
//!
//! [`cpu`] exposes a sysinfo-backed CPU/GPU sampler plus severity
//! buckets keyed to the framework's theme colors. [`perf_log`] installs
//! a tracing subscriber that rotates a single perf log file and
//! exposes the slow-threshold constants and a `u128`→`u64` helper used
//! by callers when emitting tracing fields.

mod constants;
mod cpu;
mod disk_reads;
mod measured_output;
mod perf_log;

pub use constants::CPU_SMOOTHING_WINDOW_POLLS;
pub use constants::PERF_LOG_TARGET;
pub use constants::SLOW_BG_BATCH_MS;
pub use constants::SLOW_FRAME_MS;
pub use constants::SLOW_INPUT_EVENT_MS;
#[cfg(target_os = "macos")]
pub use cpu::CoreCluster;
pub use cpu::CpuBreakdown;
pub use cpu::CpuCoreUsage;
pub use cpu::CpuMonitor;
pub use cpu::CpuPoller;
pub use cpu::CpuSeverity;
pub use cpu::CpuUsage;
pub use cpu::GpuUsage;
pub use cpu::RollingMean;
pub use cpu::blank_bar_color;
pub use cpu::filled_cells;
pub use cpu::severity;
pub use disk_reads::DiskReadBytes;
pub use disk_reads::DiskReadMeasurement;
pub use measured_output::capture_measured_output;
pub use perf_log::init;
pub use perf_log::ms;
