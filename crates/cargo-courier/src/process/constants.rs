//! The forms of the process records.

// linux record
/// The start of the arguments of a program that a search reads.
#[cfg(target_os = "linux")]
pub(super) const ARGUMENTS_BYTES: u64 = 8_192;
/// The bytes of one read of the variables of a program.
#[cfg(target_os = "linux")]
pub(super) const ENVIRONMENT_CHUNK_BYTES: usize = 4_096;
/// The process exited, and the system removes its record.
#[cfg(target_os = "linux")]
pub(super) const EXITED_STATES: [&str; 2] = ["X", "x"];
/// The flags are near the start of the descriptor record.
pub(crate) const FDINFO_BYTES: u64 = 1_024;
/// More than the longest name of a program in `/proc/<pid>/comm`.
#[cfg(target_os = "linux")]
pub(super) const NAME_BYTES: usize = 64;
/// The largest number of descriptors in one visit.
#[cfg(target_os = "linux")]
pub(super) const OPEN_FILES: usize = 4_096;
/// The position after the name of the process, as in each `_FIELD`. The name can hold spaces and
/// parentheses.
#[cfg(target_os = "linux")]
pub(super) const PARENT_FIELD: usize = 1;
/// The folder with one folder for each process.
#[cfg(target_os = "linux")]
pub(super) const PROCESSES: &str = "/proc";
#[cfg(target_os = "linux")]
pub(super) const START_FIELD: usize = 19;
#[cfg(target_os = "linux")]
pub(super) const STATE_FIELD: usize = 0;
/// The number of threads, with a first thread that exited.
#[cfg(target_os = "linux")]
pub(super) const THREADS_FIELD: usize = 17;
/// The first thread exited. The process runs while it has another thread.
#[cfg(target_os = "linux")]
pub(super) const ZOMBIE_STATE: &str = "Z";

// macos record
/// `SZOMB` in `sys/proc.h`: the process exited and its parent did not collect its status.
#[cfg(target_os = "macos")]
pub(super) const EXITED_STATUS: u32 = 5;
/// The argument that makes `proc_pidinfo` also find an exited process.
#[cfg(target_os = "macos")]
pub(super) const FIND_EXITED: u64 = 1;
/// The form of `ps -o lstart=` with `LC_ALL=C` and `TZ=UTC`.
#[cfg(target_os = "macos")]
pub(super) const START_FORMAT: &str = "%a %b %e %H:%M:%S %Y";

// record size
/// More than the largest `/proc/<pid>/stat` on Linux and than one `BSDInfo` on macOS.
pub(crate) const RECORD_BYTES: usize = 4_096;
